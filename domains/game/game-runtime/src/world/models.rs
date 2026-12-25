//! A model file, and what the game itself needs from it: triangles to collide with and clips to
//! play. The renderer takes the look of it from the same [`Model::document`].

use std::collections::BTreeMap;
use std::sync::Arc;

use animation_core::animator::Animator;
use animation_core::clip::{SampledClip, blend_poses};
use animation_core::gltf_import::import_rigged_glb_rich;
use animation_core::graph::AnimGraph;
use animation_core::graph_def::GraphDef;
use animation_core::math::Mat4;
use animation_core::skeleton::{Pose, Skeleton};
use foundation::json::{JsonValue, parse_json, to_json_compact};
use foundation::vec::Vec3;
use game_script::GraphValue;
use reflect::base64_codec::{self, Alphabet, Padding};
use scene::gltf::{GlbDocument, import_gltf_file};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Triangles {
    pub vertices: Vec<Vec3>,
    pub indices: Vec<[u32; 3]>,
}

/// A skeleton and the clips made for it.
#[derive(Debug)]
pub struct Rig {
    skeleton: Skeleton,
    /// For each joint, where the nodes above the skeleton put it.
    above: Vec<Mat4>,
    /// From the model at rest to each joint.
    inverse_bind: Vec<Mat4>,
    clips: Vec<SampledClip>,
}

#[derive(Debug)]
pub struct Model {
    pub document: GlbDocument,
    pub triangles: Triangles,
    /// Why there is none, if the file has a skeleton that cannot be used.
    pub rig: Result<Option<Arc<Rig>>, String>,
}

impl Model {
    /// `other_file` reads a file that a `.gltf` names, by its path as written there.
    pub fn new(
        bytes: Vec<u8>,
        other_file: impl Fn(&str) -> Result<Vec<u8>, String>,
    ) -> Result<Self, String> {
        let document = import_gltf_file(&bytes, &other_file).map_err(|e| e.to_string())?;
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
        let rig = if document.nodes.iter().any(|node| node.skin.is_some()) {
            // Clips are read from binary files only.
            let glb = if bytes.starts_with(b"glTF") {
                Ok(bytes)
            } else {
                pack(&bytes, other_file)
            };
            let character =
                glb.and_then(|glb| import_rigged_glb_rich(&glb).map_err(|e| e.to_string()));
            character.map(|character| {
                let mut above: Vec<Mat4> = Vec::new();
                for (joint, node) in character.skeleton.joints.iter().zip(&character.joint_nodes) {
                    // Parents come first in a skeleton.
                    let inherited = joint.parent.and_then(|parent| above.get(parent)).copied();
                    above.push(inherited.unwrap_or_else(|| {
                        let outer = document.nodes.get(*node).and_then(|node| node.parent);
                        outer.map_or(Mat4::IDENTITY, |outer| {
                            let rows = document.nodes[outer].world_matrix;
                            Mat4 {
                                cols: std::array::from_fn(|c| std::array::from_fn(|r| rows[r][c])),
                            }
                        })
                    }));
                }
                Some(Arc::new(Rig {
                    above,
                    skeleton: character.skeleton,
                    inverse_bind: character.inverse_bind,
                    clips: character.clips,
                }))
            })
        } else {
            Ok(None)
        };
        Ok(Self {
            document,
            triangles,
            rig,
        })
    }
}

/// Puts a text glTF and its buffer into one binary glTF.
fn pack(
    text: &[u8],
    other_file: impl Fn(&str) -> Result<Vec<u8>, String>,
) -> Result<Vec<u8>, String> {
    let text = std::str::from_utf8(text).map_err(|_| "is neither binary nor text glTF")?;
    let mut json = parse_json(text).map_err(|e| e.to_string())?;
    let mut buffer = Vec::new();
    if let JsonValue::Object(root) = &mut json
        && let Some(JsonValue::Array(buffers)) = root.get_mut("buffers")
        && !buffers.is_empty()
    {
        let [JsonValue::Object(only)] = buffers.as_mut_slice() else {
            return Err("has several buffers; export it as .glb".to_owned());
        };
        let uri = only.remove("uri");
        if let Some(uri) = uri.as_ref().and_then(JsonValue::as_str) {
            buffer = match uri.strip_prefix("data:") {
                Some(data) => {
                    let (_, data) = data
                        .split_once(";base64,")
                        .ok_or("has a buffer in an unknown form")?;
                    base64_codec::decode(data, Alphabet::Standard, Padding::Optional)
                        .map_err(|e| format!("has a broken buffer: {e}"))?
                }
                None => other_file(uri)?,
            };
        }
    }
    let mut json = to_json_compact(&json)
        .map_err(|e| e.to_string())?
        .into_bytes();
    json.resize(json.len().next_multiple_of(4), b' ');
    buffer.resize(buffer.len().next_multiple_of(4), 0);
    let mut out = Vec::with_capacity(28 + json.len() + buffer.len());
    let word = |out: &mut Vec<u8>, value: usize| -> Result<(), String> {
        let value = u32::try_from(value).map_err(|_| "is too large for a binary glTF")?;
        out.extend(value.to_le_bytes());
        Ok(())
    };
    out.extend(b"glTF");
    word(&mut out, 2)?;
    let tail = if buffer.is_empty() {
        0
    } else {
        8 + buffer.len()
    };
    word(&mut out, 20 + json.len() + tail)?;
    word(&mut out, json.len())?;
    out.extend(b"JSON");
    out.extend(json);
    if !buffer.is_empty() {
        word(&mut out, buffer.len())?;
        out.extend(b"BIN\0");
        out.extend(buffer);
    }
    Ok(out)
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
            let length = self.rig.clips[now.clip].duration;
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
        let v = [v.x, v.y, v.z];
        // The joint that carries the figure hangs on nodes that no clip moves.
        let above = self
            .rig
            .above
            .first()
            .map_or(Mat4::IDENTITY.cols, |m| m.cols);
        let along = |row: usize| (0..3).map(|c| above[c][row] * v[c]).sum::<f64>() as f32;
        Some((Vec3::new(along(0), along(1), along(2)), motion.yaw as f32))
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
            Motion::Clip(now) => Some(&self.rig.clips[now.clip].name),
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
                let clip = &self.rig.clips[playing.clip];
                let mut time = playing.time;
                if playing.speed < 0.0 && !playing.looping {
                    // Backwards means from the end.
                    time += clip.duration;
                }
                clip.sample(&self.rig.skeleton, time, playing.looping)
            }
            (Motion::Pose(pose), _) => pose.clone(),
            (Motion::Graph, Some(graph)) => {
                let now = graph.animator.pose();
                blend_poses(&graph.before, now, part.into()).unwrap_or_else(|_| now.clone())
            }
            (Motion::Graph, None) => Pose {
                locals: self.rig.skeleton.joints.iter().map(|j| j.rest).collect(),
            },
        }
    }

    /// For each joint of the skin, the matrix that takes the model at rest to where it is now.
    /// `part` is as in [`Self::pose`].
    pub fn joints(&self, part: f32) -> Vec<Rows> {
        let world = self.rig.skeleton.compute_world_transforms(&self.pose(part));
        // A pose always has the joints of its skeleton.
        let world = world.unwrap_or_default();
        let all = world
            .iter()
            .zip(&self.rig.above)
            .zip(&self.rig.inverse_bind);
        all.map(|((joint, above), back)| {
            let m = above.mul_mat(*joint).mul_mat(*back).cols;
            std::array::from_fn(|row| std::array::from_fn(|column| m[column][row] as f32))
        })
        .collect()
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
    /// Makes an animation graph ready for figures with this skeleton.
    pub fn compile(&self, graph: &GraphDef) -> Result<Arc<AnimGraph>, String> {
        let up = self
            .above
            .first()
            .map_or([0.0, 1.0, 0.0, 0.0], |m| m.cols[1]);
        let length = (up[0] * up[0] + up[1] * up[1] + up[2] * up[2]).sqrt();
        if graph.root_motion.is_some() && up[1] < 0.999 * length {
            return Err(
                "the skeleton is turned in its file, so root motion does not know what is up; \
                        apply the rotation of the armature and export the model again"
                    .to_owned(),
            );
        }
        AnimGraph::compile(graph, &self.skeleton, &self.clips).map_err(|e| e.to_string())
    }

    /// The names of the clips, in the order of the file.
    pub fn clip_names(&self) -> Vec<String> {
        self.clips.iter().map(|clip| clip.name.clone()).collect()
    }

    fn find(&self, clip: &str) -> Result<usize, String> {
        self.clips
            .iter()
            .position(|c| c.name == clip)
            .ok_or_else(|| {
                let names: Vec<_> = self.clips.iter().map(|c| format!("`{}`", c.name)).collect();
                format!("there is no clip `{clip}`, only {}", names.join(", "))
            })
    }
}

/// The animations of all entities.
pub type Animations = BTreeMap<game_script::EntityId, Animation>;
