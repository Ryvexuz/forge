//! A model file, and what the game itself needs from it: triangles to collide with and clips to
//! play. The renderer takes the look of it from the same [`Model::document`].

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::Path;
use std::sync::Arc;

use animation_core::clip::{SampledClip, blend_poses};
use animation_core::gltf_import::import_rigged_glb_rich;
use animation_core::math::Mat4;
use animation_core::skeleton::{Pose, Skeleton};
use foundation::json::{JsonValue, parse_json, to_json_compact};
use foundation::vec::Vec3;
use game_physics::Mesh;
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
    /// All of its triangles, to collide with.
    pub solid: Arc<Mesh>,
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
        let Triangles { vertices, indices } = triangles;
        Ok(Self {
            document,
            solid: Arc::new(Mesh::new(vertices, indices)),
            rig,
        })
    }

    /// Something that nothing collides with.
    pub(super) fn to_look_at(document: GlbDocument) -> Self {
        Self {
            document,
            solid: Arc::new(Mesh::new(Vec::new(), Vec::new())),
            rig: Ok(None),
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
}

#[derive(Clone, Debug)]
enum Fading {
    Clip(Playing),
    /// What was on screen when a new clip came in the middle of a blend.
    Pose(Pose),
}

/// The clip that one entity plays.
#[derive(Clone, Debug)]
pub struct Animation {
    rig: Arc<Rig>,
    now: Playing,
    /// What the clip takes over from, seconds since then, and how long it takes.
    from: Option<(Fading, f64, f64)>,
}

impl Animation {
    pub fn new(rig: Arc<Rig>, clip: &str, looping: bool, speed: f32) -> Result<Self, String> {
        let now = Playing {
            clip: rig.find(clip)?,
            time: 0.0,
            looping,
            speed: f64::from(speed),
        };
        Ok(Self {
            rig,
            now,
            from: None,
        })
    }

    /// Goes over to another clip in `blend` seconds.
    pub fn play(
        &mut self,
        clip: &str,
        looping: bool,
        speed: f32,
        blend: f32,
    ) -> Result<(), String> {
        let next = Self::new(self.rig.clone(), clip, looping, speed)?.now;
        // Scripts may ask for the same clip in every step. It goes on then.
        if looping && self.now.looping && next.clip == self.now.clip {
            self.now.speed = next.speed;
            return Ok(());
        }
        let blend = f64::from(blend);
        self.from = (blend > 0.0).then(|| {
            let old = match self.from {
                Some(_) => Fading::Pose(self.pose()),
                None => Fading::Clip(self.now),
            };
            (old, 0.0, blend)
        });
        self.now = next;
        Ok(())
    }

    pub fn advance(&mut self, seconds: f64) {
        self.now.time += seconds * self.now.speed;
        if let Some((fading, since, blend)) = &mut self.from {
            if let Fading::Clip(old) = fading {
                old.time += seconds * old.speed;
            }
            *since += seconds;
            if *since >= *blend {
                self.from = None;
            }
        }
    }

    /// Whether [`Self::play`] would only go on with what plays already.
    pub fn goes_on(&self, clip: &str, looping: bool, speed: f32) -> bool {
        let speed = self.now.speed == f64::from(speed);
        looping && self.now.looping && speed && self.clip() == clip
    }

    pub fn clip(&self) -> &str {
        &self.rig.clips[self.now.clip].name
    }

    pub fn pose(&self) -> Pose {
        let sample = |playing: &Playing| {
            let clip = &self.rig.clips[playing.clip];
            let mut time = playing.time;
            if playing.speed < 0.0 && !playing.looping {
                // Backwards means from the end.
                time += clip.duration;
            }
            clip.sample(&self.rig.skeleton, time, playing.looping)
        };
        let now = sample(&self.now);
        let Some((fading, since, blend)) = &self.from else {
            return now;
        };
        let old = match fading {
            Fading::Clip(old) => sample(old),
            Fading::Pose(pose) => pose.clone(),
        };
        let part = (since / blend).clamp(0.0, 1.0);
        let part = part * part * (3.0 - 2.0 * part);
        // Both have the joints of the same skeleton.
        blend_poses(&old, &now, part).unwrap_or(now)
    }

    /// For each joint of the skin, the matrix that takes the model at rest to where it is now.
    pub fn joints(&self) -> Vec<Rows> {
        let world = self.rig.skeleton.compute_world_transforms(&self.pose());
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

impl Rig {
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
