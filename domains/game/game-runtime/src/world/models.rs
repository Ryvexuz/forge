//! A model file, and what the game itself needs from it: triangles to collide with and clips to
//! play. The renderer takes the look of it from the same [`Model::document`].

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::Path;
use std::sync::Arc;

use animation_core::animator::Animator;
use animation_core::clip::blend_poses;
use animation_core::figure::Figure;
use animation_core::graph::AnimGraph;
use animation_core::graph_def::GraphDef;
use animation_core::math::Mat4;
use animation_core::skeleton::Pose;
use foundation::json::{JsonValue, parse_json};
use foundation::vec::Vec3;
use game_physics::Mesh;
use game_script::GraphValue;
use scene::gltf::{GlbDocument, import_gltf_file};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Triangles {
    pub vertices: Vec<Vec3>,
    pub indices: Vec<[u32; 3]>,
}

/// What moves in a model, and the clips for it.
#[derive(Clone, Debug)]
pub struct Rig(Figure);

#[derive(Debug)]
pub struct Model {
    pub document: GlbDocument,
    /// All of its triangles, to collide with.
    pub solid: Arc<Mesh>,
    /// `None` if nothing in the file moves.
    pub rig: Option<Arc<Rig>>,
}

impl Model {
    /// `other_file` reads a file that a `.gltf` names, by its path as written there.
    pub fn new(
        bytes: Vec<u8>,
        other_file: impl Fn(&str) -> Result<Vec<u8>, String>,
    ) -> Result<Self, String> {
        let mut document = import_gltf_file(&bytes, &other_file).map_err(|e| e.to_string())?;
        let mut triangles = Triangles::default();
        for node in &document.nodes {
            let Some(mesh) = node.mesh.and_then(|mesh| document.meshes.get(mesh)) else {
                continue;
            };
            let place = |[x, y, z]: [f32; 3]| {
                if node.skin.is_some() {
                    // The joints alone place what hangs on a skeleton.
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
                triangles
                    .vertices
                    .extend(primitive.positions.iter().map(|p| place(*p)));
                let corners = primitive.indices.as_chunks::<3>().0.iter();
                triangles
                    .indices
                    .extend(corners.map(|corner| corner.map(|index| first + index)));
            }
        }
        let Triangles { vertices, indices } = triangles;
        document.skin_moving_parts();
        let rig = Figure::from_gltf(&document).map_err(|e| e.to_string())?;
        Ok(Self {
            document,
            solid: Arc::new(Mesh::new(vertices, indices)),
            rig: rig.map(|figure| Arc::new(Rig(figure))),
        })
    }

    /// Something that nothing collides with.
    pub(super) fn to_look_at(document: GlbDocument) -> Self {
        Self {
            document,
            solid: Arc::new(Mesh::new(Vec::new(), Vec::new())),
            rig: None,
        }
    }

    /// Roughly what it takes in memory, with its pictures as they are in the file.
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
        let images = self.document.images.iter().map(|image| image.data.len());
        let solid = of(self.solid.vertices()) + of(self.solid.indices());
        parts.sum::<usize>() + images.sum::<usize>() + solid
    }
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

#[derive(Clone, Copy, Debug, PartialEq)]
struct Playing {
    clip: usize,
    time: f64,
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
}

/// An animation graph that runs on one entity. It moves in steps, so that what it tells scripts
/// does not depend on how often pictures are drawn.
struct Running {
    animator: Animator,
    /// The pose of the step before the last.
    before: Pose,
    /// Events that scripts have not heard of yet.
    events: Vec<GraphEvent>,
}

/// Something that a clip of an animation graph marks, such as a foot on the ground.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphEvent {
    pub name: String,
    /// How much of the figure's movement the clip makes up, from 0 to 1.
    pub weight: f32,
}

/// How a figure moves.
pub struct Animation {
    rig: Arc<Rig>,
    now: Motion,
    /// What it takes over from, seconds since then, and how long that takes.
    from: Option<(Motion, f64, f64)>,
    graph: Option<Box<Running>>,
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
            looping,
            speed: f64::from(speed),
            blend: 0.0,
        };
        Ok(Self {
            rig,
            now: Motion::Clip(now),
            from: None,
            graph: None,
        })
    }

    /// Follows an animation graph that was made for the same skeleton.
    pub fn with_graph(rig: Arc<Rig>, graph: Arc<AnimGraph>) -> Result<Self, String> {
        let mut animator = Animator::new(graph);
        // The first picture shows the beginning and not the skeleton at rest.
        animator.update(0.0).map_err(|e| e.to_string())?;
        let mut running = Box::new(Running {
            before: animator.pose().clone(),
            animator,
            events: Vec::new(),
        });
        running.collect();
        Ok(Self {
            rig,
            now: Motion::Graph,
            from: None,
            graph: Some(running),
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
            looping,
            speed: f64::from(speed),
            blend: f64::from(blend.max(0.0)),
        };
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
        matches!(self.now, Motion::Graph)
    }

    /// Goes back to the graph in `blend` seconds.
    pub fn resume(&mut self, blend: f32) {
        if self.graph.is_some() && !matches!(self.now, Motion::Graph) {
            self.change(Motion::Graph, f64::from(blend.max(0.0)));
        }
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

    /// Lets time pass between pictures, for clips.
    pub fn advance(&mut self, seconds: f64) {
        if let Motion::Clip(now) = &mut self.now {
            now.time += seconds * now.speed;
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
        graph
            .before
            .locals
            .clone_from(&graph.animator.pose().locals);
        let done = graph.animator.update(seconds).map_err(|e| e.to_string());
        graph.collect();
        done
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

    /// Events since this was last asked.
    pub fn take_events(&mut self) -> Vec<GraphEvent> {
        (self.graph.as_mut()).map_or_else(Vec::new, |graph| std::mem::take(&mut graph.events))
    }

    /// How far the graph moved the figure in the last step, in metres in the figure's own space,
    /// and how far it turned it, in radians about the upright axis. `None` without a graph.
    pub fn motion(&self) -> Option<(Vec3, f32)> {
        let motion = self.graph.as_ref()?.animator.root_motion();
        let v = motion.translation;
        let way = Vec3::new(v.x as f32, v.y as f32, v.z as f32);
        Some((way, motion.yaw as f32))
    }

    /// Whether an animation graph belongs to it.
    pub fn has_graph(&self) -> bool {
        self.graph.is_some()
    }

    /// The state that a machine of the graph is in or going to.
    pub fn state(&self, machine: &str) -> Option<&str> {
        self.graph.as_ref()?.animator.state(machine)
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
        let now = self.pose_of(&self.now, part);
        let Some((old, since, blend)) = &self.from else {
            return now;
        };
        let old = self.pose_of(old, part);
        let share = (since / blend).clamp(0.0, 1.0);
        let share = share * share * (3.0 - 2.0 * share);
        // Both have the joints of the same skeleton.
        blend_poses(&old, &now, share).unwrap_or(now)
    }

    fn pose_of(&self, motion: &Motion, part: f32) -> Pose {
        match (motion, &self.graph) {
            (Motion::Clip(playing), _) => {
                let clip = &self.rig.0.clips[playing.clip];
                let mut time = playing.time;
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
            (Motion::Graph, None) => Pose {
                locals: self.rig.0.skeleton.joints.iter().map(|j| j.rest).collect(),
            },
        }
    }

    /// For each joint of each skin of the document, the matrix that takes the model at rest to where it is now.
    /// `part` is as in [`Self::pose`].
    pub fn joints(&self, part: f32) -> Vec<Rows> {
        // A pose always has the joints of its skeleton.
        let all = self.rig.0.skin_matrices(&self.pose(part));
        let rows = |m: Mat4| {
            std::array::from_fn(|row| std::array::from_fn(|column| m.cols[column][row] as f32))
        };
        all.unwrap_or_default().into_iter().map(rows).collect()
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
    /// The same figure with the clips that a graph takes from other files, which `other` reads by
    /// their path as written there.
    pub fn with_clips_of(
        &self,
        graph: &GraphDef,
        mut other: impl FnMut(&str) -> Result<Arc<Self>, String>,
    ) -> Result<Self, String> {
        let mut out = self.clone();
        for def in &graph.clips {
            let named = def.clip.as_ref().unwrap_or(&def.name);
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
        Ok(out)
    }

    /// Makes an animation graph ready for figures with this skeleton.
    pub fn compile(&self, graph: &GraphDef) -> Result<Arc<AnimGraph>, String> {
        AnimGraph::compile(graph, &self.0.skeleton, &self.0.clips).map_err(|e| e.to_string())
    }

    /// The names of the clips, in the order of the file.
    pub fn clip_names(&self) -> Vec<String> {
        self.0.clips.iter().map(|clip| clip.name.clone()).collect()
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
