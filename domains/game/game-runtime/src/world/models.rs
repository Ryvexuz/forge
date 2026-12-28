//! A model file, and what the game itself needs from it: triangles to collide with and clips to
//! play. The renderer takes the look of it from the same [`Model::document`].

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::Path;
use std::sync::Arc;

use animation_core::animator::{Animator, Moment, Said};
use animation_core::clip::{SampledClip, blend_poses};
use animation_core::feet::{Feet, Footing};
use animation_core::figure::Figure;
use animation_core::figure::flinch::Flinch;
use animation_core::figure::legs::Footwork;
use animation_core::graph::AnimGraph;
use animation_core::graph_def::{ClipDef, GraphDef};
use animation_core::math::Mat4;
use animation_core::skeleton::Pose;
use foundation::file_bytes::FileBytes;
use foundation::json::{JsonValue, parse_json};
use foundation::mat::Mat3;
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_physics::{Mesh, Triangles};
use game_script::{Goal, GraphValue};
use scene::gltf::{GlbDocument, import_gltf_file, import_gltf_held};
use vfx::Air;

use super::breaking::Pieces;
use super::goals::Followers;
use super::limp::Doll;
use super::loose::Loose;
use super::state::STEP;

/// So many joints are named when one is not there.
const NAMES: usize = 12;

/// What moves in a model, and the clips for it.
#[derive(Clone, Debug)]
pub struct Rig(Figure);

#[derive(Debug)]
pub struct Model {
    pub document: Arc<GlbDocument>,
    /// All of its triangles, to collide with.
    pub solid: Arc<Mesh>,
    /// `None` if nothing in the file moves.
    pub rig: Option<Arc<Rig>>,
    /// For a model that was cut: what its joints are.
    pub pieces: Option<Pieces>,
    /// How it falls down, or why it cannot.
    pub doll: Result<Arc<Doll>, String>,
}

impl Model {
    /// `other_file` reads a file that a `.gltf` names, by its path as written there.
    pub fn new(
        bytes: Vec<u8>,
        other_file: impl Fn(&str) -> Result<Vec<u8>, String>,
    ) -> Result<Self, String> {
        Self::of(import_gltf_file(&bytes, &other_file).map_err(|e| e.to_string())?)
    }

    /// The same for one whose files others may have, too. Its pictures stay in them.
    pub fn held(
        file: &FileBytes,
        other_file: impl Fn(&str) -> Result<FileBytes, String>,
    ) -> Result<Self, String> {
        let bytes = file.read().map_err(|e| e.to_string())?;
        Self::of(import_gltf_held(file, &bytes, &other_file).map_err(|e| e.to_string())?)
    }

    /// A model that is in memory already.
    pub(super) fn of(mut document: GlbDocument) -> Result<Self, String> {
        // The joints alone place what hangs on a skeleton. For parts that get their joints below,
        // the place in the file still counts.
        let nodes = document.nodes.iter();
        let hangs: Vec<bool> = nodes.map(|node| node.skin.is_some()).collect();
        document.skin_moving_parts();
        let mut rig = Figure::from_gltf(&document).map_err(|e| e.to_string())?;
        if let Some(figure) = &mut rig {
            figure.pack().map_err(|e| e.to_string())?;
        }
        let rig = rig.map(|figure| Arc::new(Rig(figure)));
        let doll = match &rig {
            Some(rig) => Doll::of(rig, &document).map(Arc::new),
            None => Err("nothing in it can move".to_owned()),
        };
        let document = Arc::new(document);
        let solid = {
            let document = document.clone();
            Mesh::made(move || triangles_of(&document, &hangs))
        };
        Ok(Self {
            document,
            solid: Arc::new(solid),
            rig,
            pieces: None,
            doll,
        })
    }

    /// A model that collides like another one.
    pub(super) fn with_solid(document: GlbDocument, solid: GlbDocument) -> Result<Self, String> {
        let solid = Self::of(solid)?.solid;
        Ok(Self {
            solid,
            ..Self::to_look_at(document)
        })
    }

    /// Something that nothing collides with.
    pub(super) fn to_look_at(document: GlbDocument) -> Self {
        Self {
            document: Arc::new(document),
            solid: Arc::new(Mesh::new(Vec::new(), Vec::new())),
            rig: None,
            pieces: None,
            doll: Err("it is only to look at".to_owned()),
        }
    }

    /// Roughly what it takes in memory, with those of its pictures that are not on the disk.
    pub fn bytes(&self) -> usize {
        fn of<T>(list: &[T]) -> usize {
            size_of_val(list)
        }
        let parts = self
            .document
            .meshes
            .iter()
            .flat_map(|mesh| &mesh.primitives);
        let parts = parts.map(|part| {
            let targets = part.morph_targets.iter();
            let targets = targets.map(|t| of(&t.positions) + of(&t.normals) + of(&t.tangents));
            of(&part.positions)
                + of(&part.normals)
                + of(&part.texcoords)
                + of(&part.texcoords_1)
                + of(&part.colors)
                + of(&part.tangents)
                + of(&part.joints)
                + of(&part.weights)
                + of(&part.indices)
                + targets.sum::<usize>()
        });
        let images = self.document.images.iter().map(|image| image.data.held());
        // The pieces hold about the same once more, and hulls to collide with.
        let twice = if self.pieces.is_some() { 2 } else { 1 };
        parts.sum::<usize>() * twice + images.sum::<usize>()
    }
}

/// All triangles of a model at rest. `hangs` says which of its nodes belong to a skeleton.
fn triangles_of(document: &GlbDocument, hangs: &[bool]) -> Triangles {
    let mut triangles = Triangles::default();
    for (node, hangs) in document.nodes.iter().zip(hangs) {
        let Some(mesh) = node.mesh.and_then(|mesh| document.meshes.get(mesh)) else {
            continue;
        };
        let place = |[x, y, z]: [f32; 3]| {
            if *hangs {
                return Vec3::new(x, y, z);
            }
            let at = [f64::from(x), f64::from(y), f64::from(z), 1.0];
            let row = |row: usize| {
                let row = &node.world_matrix[row];
                row.iter().zip(at).map(|(m, v)| m * v).sum::<f64>() as f32
            };
            Vec3::new(row(0), row(1), row(2))
        };
        for primitive in &mesh.primitives {
            let first = triangles.vertices.len() as u32;
            let places = primitive.positions.iter().map(|p| place(*p));
            triangles.vertices.extend(places);
            let corners = primitive.indices.as_chunks::<3>().0.iter();
            let corners = corners.map(|corner| corner.map(|index| first + index));
            triangles.indices.extend(corners);
        }
    }
    triangles
}

/// How far a model file reaches from its origin at most. This reads only the description at the
/// beginning of the file and does not check it.
pub fn size_of_file(path: &Path) -> Option<f32> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut start = [0; 20];
    file.read_exact(&mut start).ok()?;
    let mut text = Vec::new();
    if start.starts_with(b"glTF") {
        let length = u32::from_le_bytes(start[12..16].try_into().ok()?);
        file.take(u64::from(length)).read_to_end(&mut text).ok()?;
    } else {
        text.extend(start);
        file.read_to_end(&mut text).ok()?;
    }
    let json = parse_json(std::str::from_utf8(&text).ok()?).ok()?;
    let list = |key: &str| json.get(key).and_then(JsonValue::as_array).unwrap_or(&[]);
    let numbers = |value: Option<&JsonValue>| -> Vec<f64> {
        let list = value.and_then(JsonValue::as_array).unwrap_or(&[]);
        list.iter().filter_map(JsonValue::as_f64).collect()
    };
    let index = |value: Option<&JsonValue>| value.and_then(JsonValue::as_f64).map(|n| n as usize);
    let length = |v: &[f64]| v.iter().map(|x| x * x).sum::<f64>().sqrt();
    let accessors = list("accessors");
    let meshes: Vec<f64> = (list("meshes").iter())
        .map(|mesh| {
            let parts = mesh.get("primitives").and_then(JsonValue::as_array);
            let corners = parts.unwrap_or(&[]).iter().filter_map(|part| {
                let positions = index(part.get("attributes")?.get("POSITION"))?;
                let positions = accessors.get(positions)?;
                let ends = ["min", "max"].map(|end| numbers(positions.get(end)));
                let far = ends[0]
                    .iter()
                    .zip(&ends[1])
                    .map(|(a, b)| a.abs().max(b.abs()));
                Some(length(&far.collect::<Vec<_>>()))
            });
            corners.fold(0.0, f64::max)
        })
        .collect();
    let nodes = list("nodes");
    // Children may come before their parents, so this goes on until nothing grows any more.
    let mut reach = vec![0.0; nodes.len()];
    for _ in 0..nodes.len().min(64) {
        let mut grows = false;
        for (at, node) in nodes.iter().enumerate() {
            let below = numbers(node.get("children")).into_iter();
            let below = below.filter_map(|child| reach.get(child as usize).copied());
            let own = index(node.get("mesh")).and_then(|mesh| meshes.get(mesh).copied());
            let far = below.chain(own).fold(0.0, f64::max);
            let matrix = numbers(node.get("matrix"));
            let (scale, away) = if let [columns @ .., _, _, _, _] = matrix.as_slice()
                && matrix.len() == 16
            {
                let scales = columns.chunks(4).map(|column| length(&column[..3]));
                (scales.fold(0.0, f64::max), length(&matrix[12..15]))
            } else {
                let scale = numbers(node.get("scale")).into_iter().map(f64::abs);
                let scale = scale.reduce(f64::max).unwrap_or(1.0);
                (scale, length(&numbers(node.get("translation"))))
            };
            let new = far * scale + away;
            grows |= new > reach[at];
            reach[at] = new;
        }
        if !grows {
            break;
        }
    }
    let far = reach.into_iter().fold(0.0, f64::max);
    Some(far as f32).filter(|far| far.is_finite())
}

/// Rows of an affine matrix.
pub type Rows = [[f32; 4]; 3];

/// How a model stands in one picture.
#[derive(Clone, Debug, PartialEq)]
pub struct ShownPose {
    /// For each joint of each skin of the document, the matrix that takes the model at rest to
    /// where it is now.
    pub joints: Vec<Rows>,
    /// How much there is of each shape, see [`GlbDocument::morph_slots`].
    pub shapes: Vec<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Playing {
    clip: usize,
    /// Where it is after the last step.
    time: f64,
    /// For how many seconds it has played.
    played: f64,
    looping: bool,
    speed: f64,
    /// Seconds in which it came in, and goes out over a graph.
    blend: f64,
}

/// What moves a figure.
#[derive(Clone, Debug)]
enum Motion {
    Clip(Playing),
    /// The entity's animation graph.
    Graph,
    /// What was on screen when something new came in the middle of a blend.
    Pose(Pose),
    /// It lies about without strength, see [`Animation::fall`].
    Limp,
}

/// The pose of something limp.
#[derive(Clone, Debug)]
struct Hanging {
    /// After the step before and now.
    poses: [Pose; 2],
    /// What it goes on with when it gets up.
    then: Motion,
    /// Whether that goes on already, because the limbs have the strength to follow it.
    goes_on: bool,
}

/// An animation graph that runs on one entity. It moves in steps, so that what it tells scripts
/// does not depend on how often pictures are drawn.
struct Running {
    animator: Animator,
    /// The pose of the step before the last.
    before: Pose,
    /// Events that scripts have not heard of yet.
    events: Vec<GraphEvent>,
    /// The ground under each foot of the graph, after the step before the last and after the last.
    ground: Vec<[Footing; 2]>,
    /// Where stretches of clips are to end, by the names that the graph has for them.
    marks: BTreeMap<String, Mark>,
}

/// Where a figure or a joint of it is to arrive, in world space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mark {
    pub place: Vec3,
    /// Which way the figure is to look then, in radians about the upright axis.
    pub facing: Option<f32>,
}

/// Where an animation graph is, for one that goes on from there later.
#[derive(Clone, Debug, PartialEq)]
pub struct KeptGraph {
    pub moment: Moment,
    /// Where stretches of clips are to end.
    pub marks: BTreeMap<String, Mark>,
}

/// What an animation graph said after a step.
#[derive(Clone, Debug)]
pub struct GraphSaid {
    said: Said,
    /// Where the stretch of a clip ends that it went through then.
    mark: Option<Mark>,
}

impl GraphSaid {
    /// The state that a machine was in or going to.
    pub fn state(&self, machine: &str) -> Option<&str> {
        self.said.state(machine)
    }

    /// How far it moved the figure in that step, in metres in the figure's own space, and how far
    /// it turned it, in radians about the upright axis. `at` is where the figure was before.
    pub fn motion(&self, at: Transform) -> (Vec3, f32) {
        let bent = self.said.warping().zip(self.mark).map(|(warping, mark)| {
            let away = at
                .rotation
                .conjugate()
                .rotate_vec(mark.place - at.translation);
            let part = |way: f32, size: f32| {
                if size == 0.0 {
                    0.0
                } else {
                    f64::from(way / size)
                }
            };
            let place = DVec3::new(
                part(away.x, at.scale.x),
                part(away.y, at.scale.y),
                part(away.z, at.scale.z),
            );
            let ahead = at.rotation.rotate_vec(Vec3::Z);
            let facing = mark
                .facing
                .map(|facing| f64::from(facing - ahead.x.atan2(ahead.z)));
            warping.toward(place, facing)
        });
        let motion = bent.unwrap_or_else(|| self.said.root_motion());
        let v = motion.translation;
        let way = Vec3::new(v.x as f32, v.y as f32, v.z as f32);
        (way, motion.yaw as f32)
    }
}

/// Something that a clip of an animation graph marks, such as a foot on the ground.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphEvent {
    pub name: String,
    /// How much of the figure's movement the clip makes up, from 0 to 1.
    pub weight: f32,
}

/// An animation graph that is ready for a figure.
#[derive(Clone, Debug)]
pub struct ReadyGraph {
    /// With the clips of the graph.
    pub rig: Arc<Rig>,
    pub graph: Arc<AnimGraph>,
    /// Its hair, tails and capes, before they swing.
    loose: Option<Loose>,
}

impl ReadyGraph {
    /// `document` is the model that the figure was made of.
    pub fn new(rig: Arc<Rig>, graph: &GraphDef, document: &GlbDocument) -> Result<Self, String> {
        let graph = AnimGraph::compile(graph, &rig.0.skeleton, &rig.0.clips);
        let graph = graph.map_err(|e| e.to_string())?;
        let loose = graph.dangles().map(|d| Loose::new(d, &rig, document));
        Ok(Self {
            loose: loose.transpose()?,
            graph,
            rig,
        })
    }
}

/// How a figure moves.
pub struct Animation {
    rig: Arc<Rig>,
    now: Motion,
    /// What it takes over from, seconds since then, and how long that takes.
    from: Option<(Motion, f64, f64)>,
    graph: Option<Box<Running>>,
    limp: Option<Box<Hanging>>,
    /// Its hair, tails and capes.
    loose: Option<Box<Loose>>,
    /// Blows that it has not got over yet.
    hit: Option<(Arc<Doll>, Flinch)>,
    /// Where the feet are a step ago and now, of somebody who keeps their balance with them.
    footed: Option<(Arc<Doll>, [Footwork; 2])>,
    /// What its head and hands follow.
    goals: Followers,
    /// Shapes that scripts have taken over from the clips, by their place in the figure: how much
    /// of each there was after the step before, and is now.
    shapes: BTreeMap<usize, [f32; 2]>,
    /// Clips that a cutscene plays over everything else, after the step before and now.
    told: [Vec<ToldClip>; 2],
}

/// A clip at some time that is not up to the figure.
#[derive(Clone, Debug)]
pub struct ToldClip {
    /// Made for this figure.
    pub clip: Arc<SampledClip>,
    /// Seconds into the clip. For one that loops this goes on over its end.
    pub time: f64,
    pub looping: bool,
    /// What is left to 1 belongs to what the figure does otherwise.
    pub weight: f32,
}

impl std::fmt::Debug for Animation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Animation")
            .field("clip", &self.clip())
            .field("has_graph", &self.has_graph())
            .finish_non_exhaustive()
    }
}

impl Animation {
    pub fn new(rig: Arc<Rig>, clip: &str, looping: bool, speed: f32) -> Result<Self, String> {
        let now = Playing {
            clip: rig.find(clip)?,
            time: 0.0,
            played: 0.0,
            looping,
            speed: f64::from(speed),
            blend: 0.0,
        };
        Ok(Self {
            rig,
            now: Motion::Clip(now),
            from: None,
            graph: None,
            limp: None,
            loose: None,
            hit: None,
            footed: None,
            goals: Followers::default(),
            shapes: BTreeMap::new(),
            told: Default::default(),
        })
    }

    /// Stays as the file has it, for models of which only shapes change.
    pub fn still(rig: Arc<Rig>) -> Self {
        Self {
            rig,
            now: Motion::Graph,
            from: None,
            graph: None,
            limp: None,
            loose: None,
            hit: None,
            footed: None,
            goals: Followers::default(),
            shapes: BTreeMap::new(),
            told: Default::default(),
        }
    }

    /// Follows an animation graph.
    pub fn with_graph(ready: &ReadyGraph) -> Result<Self, String> {
        let ReadyGraph { rig, graph, loose } = ready.clone();
        let feet = graph.feet().map_or(0, Feet::len);
        let mut animator = Animator::new(graph);
        // The first picture shows the beginning and not the skeleton at rest.
        animator.update(0.0).map_err(|e| e.to_string())?;
        let mut running = Box::new(Running {
            before: animator.pose().clone(),
            ground: vec![[Footing::LEVEL; 2]; feet],
            animator,
            events: Vec::new(),
            marks: BTreeMap::new(),
        });
        running.collect();
        Ok(Self {
            rig,
            now: Motion::Graph,
            from: None,
            graph: Some(running),
            limp: None,
            loose: loose.map(Box::new),
            hit: None,
            footed: None,
            goals: Followers::default(),
            shapes: BTreeMap::new(),
            told: Default::default(),
        })
    }

    /// Goes over to a clip in `blend` seconds. Over a graph, a clip that does not repeat gives way
    /// to the graph again at its end, and one that does, with [`Self::resume`].
    pub fn play(
        &mut self,
        clip: &str,
        looping: bool,
        speed: f32,
        blend: f32,
    ) -> Result<(), String> {
        let next = Playing {
            clip: self.rig.find(clip)?,
            time: 0.0,
            played: 0.0,
            looping,
            speed: f64::from(speed),
            blend: f64::from(blend.max(0.0)),
        };
        if let Some(limp) = &mut self.limp {
            limp.then = Motion::Clip(next);
            return Ok(());
        }
        // Scripts may change the speed of the same clip in every step. It goes on then.
        if let Motion::Clip(now) = &mut self.now
            && looping
            && now.looping
            && next.clip == now.clip
        {
            now.speed = next.speed;
            return Ok(());
        }
        self.change(Motion::Clip(next), next.blend);
        Ok(())
    }

    /// Whether nothing plays over the graph.
    pub fn follows_graph(&self) -> bool {
        let now = self.limp.as_ref().map_or(&self.now, |limp| &limp.then);
        matches!(now, Motion::Graph)
    }

    /// Goes back to the graph in `blend` seconds.
    pub fn resume(&mut self, blend: f32) {
        if let Some(limp) = &mut self.limp {
            limp.then = Motion::Graph;
        } else if self.graph.is_some() && !matches!(self.now, Motion::Graph) {
            self.change(Motion::Graph, f64::from(blend.max(0.0)));
        }
    }

    /// What it does before a step and after it, for limbs that go on moving like that.
    pub fn swing(&self, seconds: f64) -> [Pose; 2] {
        let now = self.pose(1.0);
        let before = match (&self.now, &self.from) {
            (Motion::Clip(playing), None) => {
                let mut before = *playing;
                before.time -= seconds * before.speed;
                let mut pose = self.pose_of(&Motion::Clip(before), 1.0);
                self.goals.apply(&self.rig, &mut pose, true, 0.0);
                pose = self.shaken(pose, 0.0);
                self.goals.apply(&self.rig, &mut pose, false, 0.0);
                pose
            }
            (Motion::Graph, None) => self.pose(0.0),
            _ => now.clone(),
        };
        [before, now]
    }

    pub fn is_limp(&self) -> bool {
        self.limp.is_some()
    }

    /// From now on it is posed by [`Self::hang`] alone, as `doll` falls.
    pub fn fall(&mut self, doll: &Doll, pose: Pose, blend: f64) {
        if self.limp.is_some() {
            return;
        }
        if let Some(loose) = &mut self.loose {
            loose.leave(doll.joints().collect());
        }
        let then = self.now.clone();
        self.change(Motion::Limp, blend);
        let poses = [pose.clone(), pose];
        self.hit = None;
        self.footed = None;
        self.goals.rest();
        self.limp = Some(Box::new(Hanging {
            poses,
            then,
            goes_on: false,
        }));
        for foot in self.graph.iter_mut().flat_map(|graph| &mut graph.ground) {
            *foot = [Footing::LEVEL; 2];
        }
    }

    /// Whether something limp plays on, for its limbs to follow.
    pub fn go_on(&mut self, goes_on: bool) {
        if let Some(limp) = &mut self.limp {
            limp.goes_on = goes_on;
        }
    }

    /// The pose that something limp would be in if it had all its strength, as long as it plays on.
    pub fn wanted(&self) -> Option<Pose> {
        let limp = self.limp.as_ref().filter(|limp| limp.goes_on)?;
        Some(self.pose_of(&limp.then, 1.0))
    }

    /// Takes a blow where it stands. See [`Doll::blow`].
    pub fn flinch(
        &mut self,
        doll: &Arc<Doll>,
        blow: (Option<Vec3>, Vec3),
        stiff: f32,
    ) -> Result<(), String> {
        let pose = self.pose(1.0);
        let known = self
            .hit
            .take()
            .filter(|(known, _)| Arc::ptr_eq(known, doll));
        let mut flinch = known.map(|(_, flinch)| flinch);
        let hit = doll.blow(&mut flinch, &pose, blow, stiff);
        self.hit = flinch.map(|flinch| (doll.clone(), flinch));
        hit
    }

    /// A pose with the blows on it.
    fn shaken(&self, mut pose: Pose, part: f32) -> Pose {
        if let Some((doll, flinch)) = &self.hit {
            doll.bend(flinch, &mut pose, part);
        }
        if let Some((doll, [before, now])) = &self.footed {
            doll.stand(&before.toward(*now, part.into()), &mut pose);
        }
        pose
    }

    /// Puts the feet somewhere else for the next step, or not any more.
    pub fn stand(&mut self, doll: &Arc<Doll>, work: Option<Footwork>) {
        self.footed = work.map(|work| {
            // Nothing of it was to be seen before, where it is now.
            let begins = Footwork { part: 0.0, ..work };
            let before = match &self.footed {
                Some((known, [_, now])) if Arc::ptr_eq(known, doll) => *now,
                _ => begins,
            };
            (doll.clone(), [before, work])
        });
    }

    /// The pose without what the feet do to keep the balance.
    pub fn pose_before_balance(&self) -> Pose {
        let mut pose = self.played(1.0);
        if let Some((doll, flinch)) = &self.hit {
            doll.bend(flinch, &mut pose, 1.0);
        }
        pose
    }

    /// Follows the limbs by a step. `follow` turns the last pose into the next.
    pub fn hang(
        &mut self,
        follow: impl FnOnce(&mut Pose) -> Result<(), String>,
    ) -> Result<(), String> {
        let Some(limp) = &mut self.limp else {
            return Ok(());
        };
        let [before, now] = &mut limp.poses;
        before.locals.clone_from(&now.locals);
        follow(now)
    }

    /// Goes back to what it did, or to what it was told since, in `blend` seconds. The way there
    /// begins at the last pose, which `follow` may change.
    pub fn rise(
        &mut self,
        blend: f32,
        follow: impl FnOnce(&mut Pose) -> Result<(), String>,
    ) -> Result<(), String> {
        let Some(limp) = self.limp.take() else {
            return Ok(());
        };
        let Hanging {
            poses: [_, mut pose],
            then,
            ..
        } = *limp;
        let followed = follow(&mut pose);
        if let Some(loose) = &mut self.loose {
            loose.leave(Vec::new());
        }
        self.now = then;
        self.from = (blend > 0.0).then(|| (Motion::Pose(pose), 0.0, blend.into()));
        followed
    }

    fn change(&mut self, next: Motion, blend: f64) {
        self.from = (blend > 0.0).then(|| {
            let old = match self.from {
                Some(_) => Motion::Pose(self.pose(1.0)),
                None => self.now.clone(),
            };
            (old, 0.0, blend)
        });
        self.now = next;
    }

    /// Lets time pass for clips.
    pub fn advance(&mut self, seconds: f64) {
        if let Some((_, flinch)) = &mut self.hit {
            flinch.step(seconds);
            if flinch.is_over() {
                self.hit = None;
            }
        }
        if let Some(limp) = self.limp.as_mut().filter(|limp| limp.goes_on)
            && let Motion::Clip(then) = &mut limp.then
        {
            then.time += seconds * then.speed;
            then.played += seconds;
            let over = then.time.abs() >= self.rig.0.clips[then.clip].duration;
            if self.graph.is_some() && !then.looping && over {
                limp.then = Motion::Graph;
            }
        }
        if let Motion::Clip(now) = &mut self.now {
            now.time += seconds * now.speed;
            now.played += seconds;
            let length = self.rig.0.clips[now.clip].duration;
            // It has faded out when the last movement is over.
            let left = (length - now.time.abs()) / now.speed.abs().max(1e-6);
            if self.graph.is_some() && !now.looping && left <= now.blend {
                let blend = now.blend.min(left.max(0.0));
                self.change(Motion::Graph, blend);
                return;
            }
        }
        if let Some((old, since, blend)) = &mut self.from {
            if let Motion::Clip(old) = old {
                old.time += seconds * old.speed;
                old.played += seconds;
            }
            *since += seconds;
            if *since >= *blend {
                self.from = None;
            }
        }
    }

    /// Plays one step of the graph, if there is one.
    pub fn step(&mut self, seconds: f64) -> Result<(), String> {
        let Some(graph) = &mut self.graph else {
            return Ok(());
        };
        if self.limp.as_ref().is_some_and(|limp| !limp.goes_on) {
            return Ok(());
        }
        graph
            .before
            .locals
            .clone_from(&graph.animator.pose().locals);
        if !graph.marks.is_empty()
            && let Some(over) = graph.animator.warping().filter(|warping| warping.ends())
        {
            graph.marks.remove(over.name());
        }
        let done = graph.animator.update(seconds).map_err(|e| e.to_string());
        graph.collect();
        done
    }

    /// The clip that plays, and how many seconds into it.
    pub fn clip_time(&self) -> Option<(String, f64)> {
        let Motion::Clip(now) = &self.now else {
            return None;
        };
        Some((self.rig.0.clips[now.clip].name.clone(), now.time))
    }

    /// Goes on from there if it still plays that clip.
    pub fn set_clip_time(&mut self, clip: &str, time: f64) {
        if self.clip() == Some(clip)
            && let Motion::Clip(now) = &mut self.now
        {
            now.time = time;
            now.played = time.abs() / now.speed.abs().max(1e-6);
        }
    }

    /// Where its graph is.
    pub fn kept_graph(&self) -> Option<KeptGraph> {
        let graph = self.graph.as_ref()?;
        Some(KeptGraph {
            moment: graph.animator.moment(),
            marks: graph.marks.clone(),
        })
    }

    /// Lets its graph go on from there, with the values that it has been given.
    pub fn go_on_from(&mut self, kept: &KeptGraph) -> Result<(), String> {
        let Some(graph) = &mut self.graph else {
            return Ok(());
        };
        let went = graph.animator.go_on_from(&kept.moment);
        went.map_err(|e| e.to_string())?;
        graph.before.clone_from(graph.animator.pose());
        for (name, mark) in &kept.marks {
            if graph.animator.graph().warps().any(|known| known == name) {
                graph.marks.insert(name.clone(), *mark);
            }
        }
        Ok(())
    }

    /// The blows that it has not got over yet, as numbers.
    pub fn kept_blows(&self) -> Option<Vec<f64>> {
        self.hit.as_ref().map(|(_, flinch)| flinch.numbers())
    }

    /// Nothing happens if they are of another figure.
    pub fn put_back_blows(&mut self, doll: &Arc<Doll>, blows: &[f64]) {
        self.hit = doll.flinching(blows).map(|flinch| (doll.clone(), flinch));
    }

    /// Where its feet are a step ago and now, if they keep its balance.
    pub fn footed(&self) -> Option<[Footwork; 2]> {
        self.footed.as_ref().map(|(_, footed)| *footed)
    }

    /// Whether it has an animation graph with a value of this name.
    pub fn has_value(&self, name: &str) -> bool {
        let graph = self.graph.as_ref();
        graph.is_some_and(|graph| graph.animator.graph().param(name).is_some())
    }

    /// Gives the graph a value. It says what a graph has if the name or the type is wrong.
    pub fn set(&mut self, name: &str, value: GraphValue) -> Result<(), String> {
        let graph = self.graph.as_mut().ok_or("it has no animation graph")?;
        let animator = &mut graph.animator;
        let id = (animator.graph().param(name))
            .ok_or_else(|| format!("its animation graph has no value `{name}`"))?;
        match value {
            GraphValue::Number(value) => animator.set_float(id, value),
            GraphValue::Switch(value) => animator.set_bool(id, value),
            GraphValue::Trigger => animator.set_trigger(id),
        }
        .map_err(|e| e.to_string())
    }

    /// Lets the stretches of clips that the graph calls `name` end at a mark, once, or with `None`
    /// where the clips end.
    pub fn warp(&mut self, name: &str, mark: Option<Mark>) -> Result<(), String> {
        let graph = self.graph.as_mut().ok_or("it has no animation graph")?;
        let all = graph.animator.graph();
        if !all.warps().any(|known| known == name) {
            let mut names: Vec<_> = all.warps().map(|name| format!("`{name}`")).collect();
            names.dedup();
            return Err(match names.len() {
                0 => "its animation graph has no `warps`".to_owned(),
                _ => format!(
                    "its animation graph has no warp `{name}`, only {}",
                    names.join(", ")
                ),
            });
        }
        match mark {
            Some(mark) => {
                graph.marks.insert(name.to_owned(), mark);
            }
            None => {
                graph.marks.remove(name);
            }
        }
        Ok(())
    }

    /// Sets how much there is of a shape, whatever is played, or gives it back with `None`.
    pub fn set_shape(&mut self, name: &str, weight: Option<f32>) -> Result<(), String> {
        let named = self.rig.0.shapes().enumerate();
        let slots: Vec<usize> = named.filter(|(_, n)| *n == name).map(|(i, _)| i).collect();
        if slots.is_empty() {
            let mut names: Vec<_> = self.rig.0.shapes().map(|n| format!("`{n}`")).collect();
            names.sort_unstable();
            names.dedup();
            return Err(match names.len() {
                0 => "its model has no shapes".to_owned(),
                _ => format!("its model has no shape `{name}`, only {}", names.join(", ")),
            });
        }
        for slot in slots {
            match weight {
                Some(weight) => {
                    let known = self.shapes.entry(slot).or_insert([weight; 2]);
                    known[1] = weight;
                }
                None => {
                    self.shapes.remove(&slot);
                }
            }
        }
        Ok(())
    }

    /// How much there is of each shape, by name. Of several with one name the first counts.
    pub fn shapes(&self) -> BTreeMap<&str, f32> {
        let mut out = BTreeMap::new();
        for (name, weight) in self.rig.0.shapes().zip(self.weights(&self.pose(1.0), 1.0)) {
            out.entry(name).or_insert(weight);
        }
        out
    }

    /// Lets a cutscene play these clips over everything else, until it says something else. With
    /// `jump` they do not go on from what it said before.
    pub fn tell(&mut self, clips: Vec<ToldClip>, jump: bool) {
        if jump {
            self.told[0].clone_from(&clips);
        }
        self.told[1] = clips;
    }

    /// Whether a cutscene has a say in how the figure moves.
    pub fn is_told(&self) -> bool {
        !self.told[1].is_empty()
    }

    /// The pose with the clips of a cutscene over it.
    fn follow_told(&self, mut pose: Pose, part: f32) -> Pose {
        let [before, now] = &self.told;
        let at_part = |told: &ToldClip| {
            let same = |old: &&ToldClip| Arc::ptr_eq(&old.clip, &told.clip);
            match before.iter().find(same) {
                Some(old) => (
                    old.time + (told.time - old.time) * f64::from(part),
                    old.weight + (told.weight - old.weight) * part,
                ),
                None => (told.time, told.weight),
            }
        };
        let all: f32 = now.iter().map(|told| at_part(told).1).sum();
        // What the figure does otherwise has what they leave.
        let mut share = (1.0 - all).max(0.0);
        for told in now {
            let (time, weight) = at_part(told);
            if weight <= 0.0 {
                continue;
            }
            share += weight;
            let over = f64::from(weight / share);
            let next = told.clip.sample(&self.rig.0.skeleton, time, told.looping);
            pose = blend_poses(&pose, &next, over).unwrap_or(next);
        }
        pose
    }

    /// What scripts set from now on belongs to the next step.
    pub fn begin_step(&mut self) {
        let [before, now] = &mut self.told;
        before.clone_from(now);
        for weight in self.shapes.values_mut() {
            weight[0] = weight[1];
        }
    }

    fn weights(&self, pose: &Pose, part: f32) -> Vec<f32> {
        let mut out = self.rig.0.shape_weights(pose);
        for (slot, [before, now]) in &self.shapes {
            if let Some(weight) = out.get_mut(*slot) {
                *weight = before + (now - before) * part;
            }
        }
        out
    }

    /// Events since this was last asked.
    pub fn take_events(&mut self) -> Vec<GraphEvent> {
        (self.graph.as_mut()).map_or_else(Vec::new, |graph| std::mem::take(&mut graph.events))
    }

    /// What its graph says after the last step. `None` without a graph.
    pub fn said(&self) -> Option<GraphSaid> {
        let graph = self.graph.as_ref()?;
        let said = graph.animator.said();
        let mark = said
            .warping()
            .and_then(|warping| graph.marks.get(warping.name()));
        let mark = mark.copied();
        Some(GraphSaid { said, mark })
    }

    /// Whether an animation graph belongs to it.
    pub fn has_graph(&self) -> bool {
        self.graph.is_some()
    }

    /// The state that a machine of the graph is in or going to.
    pub fn state(&self, machine: &str) -> Option<&str> {
        self.graph.as_ref()?.animator.state(machine)
    }

    /// The clip that leads in the state that a machine of the graph is in, and how many seconds
    /// into it that is.
    pub fn playing(&self, machine: &str) -> Option<(&str, f64)> {
        self.graph.as_ref()?.animator.playing(machine)
    }

    /// Every state that still shows in a machine of the graph, the oldest first, with its share
    /// and how far it is in its cycle.
    pub fn blending(&self, machine: &str) -> Vec<(&str, f64, f64)> {
        let graph = self.graph.as_ref();
        graph.map_or_else(Vec::new, |graph| graph.animator.blending(machine).collect())
    }

    /// Whether [`Self::play`] would only go on with what plays already.
    pub fn goes_on(&self, clip: &str, looping: bool, speed: f32) -> bool {
        matches!(&self.now, Motion::Clip(now)
            if looping && now.looping && now.speed == f64::from(speed))
            && self.clip() == Some(clip)
    }

    /// The clip that plays, unless the graph decides.
    pub fn clip(&self) -> Option<&str> {
        match &self.now {
            Motion::Clip(now) => Some(&self.rig.0.clips[now.clip].name),
            _ => None,
        }
    }

    /// `part` is how far the picture is on the way from the last step but one to the last.
    pub fn pose(&self, part: f32) -> Pose {
        let mut pose = self.pose_without_hands(part);
        if self.limp.is_none() {
            self.goals.apply(&self.rig, &mut pose, false, part);
        }
        pose
    }

    /// Before the hands go to what they hold on to.
    fn pose_without_hands(&self, part: f32) -> Pose {
        let mut pose = self.played(part);
        if self.limp.is_none() {
            self.goals.apply(&self.rig, &mut pose, true, part);
        }
        self.shaken(pose, part)
    }

    /// What clips, graphs and cutscenes make of it.
    fn played(&self, part: f32) -> Pose {
        let pose = self.own_pose(part);
        match self.told[1].is_empty() || self.limp.is_some() {
            true => pose,
            false => self.follow_told(pose, part),
        }
    }

    /// Whether something of it follows a goal. Nothing does while it is limp.
    pub fn has_goals(&self) -> bool {
        self.limp.is_none() && !self.goals.is_empty()
    }

    /// Whether a hand of it reaches for something.
    pub fn reaches(&self) -> bool {
        self.limp.is_none() && self.goals.reach()
    }

    pub fn followers(&self) -> &Followers {
        &self.goals
    }

    /// Gives it a goal instead of the one with the same key. With `there` it has been at it for a
    /// while.
    pub fn set_goal(&mut self, goal: &Goal, there: bool) -> Result<(), String> {
        self.goals.set(&self.rig, goal, there)
    }

    pub fn end_goal(&mut self, key: &str) {
        self.goals.end(key);
    }

    /// Lets the head, or else the hands, follow their goals by a step. `marks` says where these are
    /// in the space of the figure.
    pub fn follow(
        &mut self,
        aims: bool,
        marks: &BTreeMap<String, Transform>,
    ) -> Result<(), String> {
        let pose = if aims {
            self.played(1.0)
        } else {
            self.pose_without_hands(1.0)
        };
        let done = self.goals.step(&self.rig, pose, aims, marks);
        done.map_err(|e| e.to_string())
    }

    /// Without what a cutscene says.
    fn own_pose(&self, part: f32) -> Pose {
        let now = self.pose_of(&self.now, part);
        let Some((old, since, blend)) = &self.from else {
            return now;
        };
        let old = self.pose_of(old, part);
        let since = since - (1.0 - f64::from(part)) * STEP;
        let share = (since / blend).clamp(0.0, 1.0);
        let share = share * share * (3.0 - 2.0 * share);
        // Both have the joints of the same skeleton.
        blend_poses(&old, &now, share).unwrap_or(now)
    }

    fn pose_of(&self, motion: &Motion, part: f32) -> Pose {
        if let (Motion::Limp, Some(limp)) = (motion, &self.limp) {
            let [before, now] = &limp.poses;
            return blend_poses(before, now, part.into()).unwrap_or_else(|_| now.clone());
        }
        match (motion, &self.graph) {
            (Motion::Clip(playing), _) => {
                let clip = &self.rig.0.clips[playing.clip];
                let back = ((1.0 - f64::from(part)) * STEP).min(playing.played);
                let mut time = playing.time - back * playing.speed;
                if playing.speed < 0.0 && !playing.looping {
                    // Backwards means from the end.
                    time += clip.duration;
                }
                clip.sample(&self.rig.0.skeleton, time, playing.looping)
            }
            (Motion::Pose(pose), _) => pose.clone(),
            (Motion::Graph, Some(graph)) => {
                let now = graph.animator.pose();
                blend_poses(&graph.before, now, part.into()).unwrap_or_else(|_| now.clone())
            }
            (Motion::Graph, None) | (Motion::Limp, _) => Pose {
                locals: self.rig.0.skeleton.joints.iter().map(|j| j.rest).collect(),
            },
        }
    }

    pub fn has_feet(&self) -> bool {
        let graph = self.graph.as_ref().filter(|_| self.limp.is_none());
        graph.is_some_and(|graph| !graph.ground.is_empty())
    }

    /// Where the feet are on level ground, in the space of the figure, and how far up and down
    /// each can go.
    pub fn feet(&self) -> Vec<(Vec3, f32)> {
        let feet = self.graph.as_ref().and_then(|g| g.animator.graph().feet());
        let spots = feet.map(|feet| {
            let above = self.rig.0.above(feet.hips());
            feet.spots(&self.rig.0.skeleton, above, &self.pose(1.0))
        });
        let spots = spots.and_then(Result::ok).unwrap_or_default().into_iter();
        let spot = |(at, reach): (animation_core::math::Vec3, f64)| {
            let at = at.to_array().map(|v| v as f32);
            (Vec3::from_array(at), reach as f32)
        };
        spots.map(spot).collect()
    }

    /// Lets the feet go a part of the way to the ground under them. Without any the figure is in
    /// the air.
    pub fn follow_ground(&mut self, ground: &[Footing], part: f64) {
        let feet = self.graph.iter_mut().flat_map(|graph| &mut graph.ground);
        for (foot, now) in feet.enumerate() {
            let to = ground.get(foot).copied().unwrap_or(Footing::LEVEL);
            now[0] = now[1];
            now[1] = now[0].toward(to, part);
            if now[1].lift.abs() < 1e-4 && now[1].normal.y > 0.999_999 {
                now[1] = Footing::LEVEL;
            }
        }
    }

    /// Whether it has hair, a tail or a cape that swings.
    pub fn has_loose(&self) -> bool {
        self.loose.is_some()
    }

    /// Lets hair, tails and capes swing by a step. `at` is where the figure is before and after it.
    pub fn swing_loose(&mut self, at: [Transform; 2], air: Air, seconds: f64) {
        if let Some(mut loose) = self.loose.take() {
            loose.step(&self.rig, &self.held(1.0), at, air, seconds);
            self.loose = Some(loose);
        }
    }

    /// The pose as it is drawn.
    fn drawn(&self, part: f32) -> Pose {
        let mut pose = self.held(part);
        if let Some(loose) = &self.loose {
            loose.apply(&self.rig, &mut pose, part);
        }
        pose
    }

    /// With the feet on the ground and the hands where they belong, but hair and capes as the clips
    /// have them.
    fn held(&self, part: f32) -> Pose {
        let mut pose = self.pose_without_hands(part);
        if let Some(graph) = self.graph.as_ref().filter(|_| self.limp.is_none())
            && let Some(feet) = graph.animator.graph().feet()
        {
            let ground = graph.ground.iter();
            let ground: Vec<_> = ground.map(|[a, b]| a.toward(*b, part.into())).collect();
            // They were counted when the graph began.
            let above = self.rig.0.above(feet.hips());
            let _ = feet.place(&self.rig.0.skeleton, above, &mut pose, &ground);
        }
        if self.limp.is_none() {
            self.goals.apply(&self.rig, &mut pose, false, part);
        }
        pose
    }

    /// Where the joints are after the last step, for what is fastened to them.
    pub fn joints(&self) -> Joints<'_> {
        Joints::new(&self.rig, &self.pose(1.0))
    }

    /// Where the joints are in a picture. `part` is as in [`Self::pose`].
    pub fn drawn_joints(&self, part: f32) -> Joints<'_> {
        Joints::new(&self.rig, &self.drawn(part))
    }

    /// What the renderer needs to know. `part` is as in [`Self::pose`].
    pub fn shown(&self, part: f32) -> ShownPose {
        let pose = self.drawn(part);
        // A pose always has the joints of its skeleton.
        let all = self.rig.0.skin_matrices(&pose);
        let rows = |m: Mat4| {
            std::array::from_fn(|row| std::array::from_fn(|column| m.cols[column][row] as f32))
        };
        ShownPose {
            joints: all.unwrap_or_default().into_iter().map(rows).collect(),
            shapes: self.weights(&pose, part),
        }
    }
}

/// Where the joints of a figure are in its own space.
pub struct Joints<'a> {
    rig: &'a Rig,
    all: Vec<Mat4>,
}

impl<'a> Joints<'a> {
    fn new(rig: &'a Rig, pose: &Pose) -> Self {
        // A pose always has the joints of its skeleton.
        let all = rig.0.skeleton.compute_world_transforms(pose);
        Self {
            rig,
            all: all.unwrap_or_default(),
        }
    }

    /// Where a joint is and how it is turned. Its size is left out: skeletons are often made in
    /// centimetres.
    pub fn get(&self, joint: usize) -> Transform {
        let Some(at) = self.all.get(joint) else {
            return Transform::IDENTITY;
        };
        let at = self.rig.0.above(joint).mul_mat(*at);
        let column = |i: usize| {
            let [x, y, z, _] = at.cols[i];
            DVec3::new(x, y, z)
        };
        let spot = column(3).to_array().map(|v| v as f32);
        let x = column(0) * (1.0 / column(0).length().max(1e-12));
        // At a right angle to each other, also if something is squeezed.
        let z = x.cross(column(1));
        let turn = if z.length() > 1e-12 {
            let z = z * (1.0 / z.length());
            let single = |v: DVec3| Vec3::from_array(v.to_array().map(|v| v as f32));
            Quat::from_mat3(Mat3::from_cols(single(x), single(z.cross(x)), single(z)))
        } else {
            // It is squeezed to nothing.
            Quat::IDENTITY
        };
        Transform::new(Vec3::from_array(spot), turn, Vec3::ONE)
    }
}

impl Running {
    /// Keeps the events of the last update.
    fn collect(&mut self) {
        let graph = self.animator.graph();
        let events = self.animator.events().iter().map(|event| GraphEvent {
            name: graph.event_name(event.name).to_owned(),
            weight: event.weight as f32,
        });
        self.events.extend(events);
    }
}

impl Rig {
    pub fn figure(&self) -> &Figure {
        &self.0
    }

    /// The same figure with the clips that a graph takes from other files, which `other` reads by
    /// their path as written there.
    pub fn with_clips_of(
        &self,
        graph: &GraphDef,
        mut other: impl FnMut(&str) -> Result<Arc<Self>, String>,
    ) -> Result<Self, String> {
        let mut out = self.clone();
        // A clip that is used twice, such as once mirrored, is in memory once.
        let mut again: Vec<(&str, &str)> = Vec::new();
        for (i, def) in graph.clips.iter().enumerate() {
            let named = def.clip.as_ref().unwrap_or(&def.name);
            let same = |other: &&ClipDef| {
                other.file == def.file && other.clip.as_ref().unwrap_or(&other.name) == named
            };
            if let Some(first) = graph.clips[..i].iter().find(same)
                && def.name != *named
            {
                again.push((&first.name, &def.name));
                continue;
            }
            let in_clip = |e: String| format!("clip `{}`: {e}", def.name);
            let from = match &def.file {
                Some(file) => other(file).map_err(in_clip)?,
                None if *named == def.name => continue,
                None => Arc::new(self.clone()),
            };
            let clip = &from.0.clips[from.find(named).map_err(in_clip)?];
            let adopted = self.0.adopt(clip, &from.0, &graph.joints);
            let mut clip = adopted.map_err(|e| in_clip(e.to_string()))?;
            clip.name.clone_from(&def.name);
            // It goes before a clip of the figure with the same name.
            out.0.clips.retain(|known| known.name != def.name);
            out.0.clips.push(clip);
        }
        out.0.pack().map_err(|e| e.to_string())?;
        for (first, name) in again {
            let mut clip = out.0.clips[out.find(first)?].clone();
            name.clone_into(&mut clip.name);
            out.0.clips.retain(|known| known.name != name);
            out.0.clips.push(clip);
        }
        Ok(out)
    }

    /// The names of the clips, in the order of the file.
    pub fn clip_names(&self) -> Vec<String> {
        self.0.clips.iter().map(|clip| clip.name.clone()).collect()
    }

    /// A clip for this figure, from another one if that is said.
    pub fn take_clip(&self, from: Option<&Self>, clip: &str) -> Result<SampledClip, String> {
        let owner = from.unwrap_or(self);
        let found = &owner.0.clips[owner.find(clip)?];
        match from {
            Some(from) => {
                let adopted = self.0.adopt(found, &from.0, &BTreeMap::new());
                adopted.map_err(|e| e.to_string())
            }
            None => Ok(found.clone()),
        }
    }

    /// Seconds.
    pub fn clip_length(&self, clip: &str) -> Option<f64> {
        let clip = self.0.clips.iter().find(|known| known.name == clip)?;
        Some(clip.duration)
    }

    /// The names of the joints, each after the one it hangs on.
    pub fn joint_names(&self) -> impl Iterator<Item = &str> {
        let joints = self.0.skeleton.joints.iter();
        joints.map(|joint| joint.name.as_str())
    }

    /// A joint by its name in the file.
    pub fn joint(&self, name: &str) -> Result<usize, String> {
        self.0.skeleton.joint_index(name).ok_or_else(|| {
            let all = self.0.skeleton.joints.len();
            let names = self.joint_names().take(NAMES);
            let mut names = names.map(|n| format!("`{n}`")).collect::<Vec<_>>();
            if all > NAMES {
                names.push(format!("{} more", all - NAMES));
            }
            format!("there is no joint `{name}`, only {}", names.join(", "))
        })
    }

    /// Where the joints are in the model as it is in its file.
    pub fn at_rest(&self) -> Joints<'_> {
        Joints::new(self, &self.0.skeleton.rest_pose())
    }

    fn find(&self, clip: &str) -> Result<usize, String> {
        self.0
            .clips
            .iter()
            .position(|c| c.name == clip)
            .ok_or_else(|| {
                let names: Vec<_> = self
                    .0
                    .clips
                    .iter()
                    .map(|c| format!("`{}`", c.name))
                    .collect();
                format!("there is no clip `{clip}`, only {}", names.join(", "))
            })
    }
}

/// The animations of all entities.
pub type Animations = BTreeMap<game_script::EntityId, Animation>;
