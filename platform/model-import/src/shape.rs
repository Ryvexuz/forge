//! Nodes, surfaces, skeletons and face shapes.
use std::collections::HashMap;

use serde_json::{Map, Value, json};
use ufbx::{Matrix, Mesh, Node, Real, Scene, Vec3};

use crate::glb::{File, Of};
use crate::material::Materials;

/// Where each node of the source is in the new file. The root has no place in it.
pub struct Nodes(Vec<Option<usize>>);

impl Nodes {
    pub fn new(scene: &Scene) -> Self {
        let mut next = 0..;
        Self(
            scene
                .nodes
                .iter()
                .map(|node| if node.is_root { None } else { next.next() })
                .collect(),
        )
    }

    pub fn place(&self, node: &Node) -> Option<usize> {
        self.at(node.element.typed_id)
    }

    pub fn at(&self, typed: u32) -> Option<usize> {
        self.0.get(typed as usize).copied().flatten()
    }
}

/// What was made of the surfaces.
#[derive(Default)]
pub struct Shapes {
    pub triangles: usize,
    pub joints: usize,
    /// For each node with face shapes: its place, and the channel of the source that sets each of them.
    pub faces: Vec<(usize, Vec<u32>)>,
}

pub fn three(v: Vec3) -> [f32; 3] {
    [v.x as f32, v.y as f32, v.z as f32]
}

pub fn number(v: Real) -> f32 {
    v as f32
}

/// One corner, with everything in which it can differ from another at the same place.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Corner {
    /// The point of the source.
    point: u32,
    normal: [u32; 3],
    picture: [[u32; 2]; 2],
    color: [u8; 4],
}

/// The corners of all triangles with one material.
#[derive(Default)]
struct Part {
    corners: Vec<Corner>,
    known: HashMap<Corner, u32>,
    indices: Vec<u32>,
}

/// A mesh as one of the nodes wears it: the same surfaces may have other materials elsewhere.
type Worn = (u32, Vec<u32>);

pub fn add(
    scene: &Scene,
    nodes: &Nodes,
    materials: &mut Materials,
    out: &mut File,
    notes: &mut Vec<String>,
) -> Shapes {
    let mut shapes = Shapes::default();
    let mut made: HashMap<Worn, Option<Made>> = HashMap::new();
    let (mut simpler, mut hidden) = (0, 0);
    let mut entries: Vec<Value> = Vec::new();
    for node in &scene.nodes {
        let Some(place) = nodes.place(node) else {
            continue;
        };
        let mut entry = Map::new();
        entry.insert("name".to_owned(), json!(&*node.element.name));
        let at = &node.local_transform;
        entry.insert("translation".to_owned(), json!(three(at.translation)));
        let q = ufbx::quat_normalize(at.rotation);
        entry.insert(
            "rotation".to_owned(),
            json!([q.x, q.y, q.z, q.w].map(number)),
        );
        entry.insert("scale".to_owned(), json!(three(at.scale)));
        let children: Vec<usize> = node
            .children
            .iter()
            .filter_map(|it| nodes.place(it))
            .collect();
        if !children.is_empty() {
            entry.insert("children".to_owned(), json!(children));
        }
        if let Some(mesh) = &node.mesh {
            if is_simpler(node) {
                simpler += 1;
            } else if !node.visible {
                hidden += 1;
            } else {
                let worn = node
                    .materials
                    .iter()
                    .map(|it| it.element.typed_id)
                    .collect();
                let key: Worn = (mesh.element.typed_id, worn);
                let own = made
                    .entry(key)
                    .or_insert_with(|| surface(mesh, node, nodes, materials, out, notes));
                if let Some(own) = own {
                    shapes.triangles += own.triangles;
                    entry.insert("mesh".to_owned(), json!(own.mesh));
                    if let Some((skin, joints)) = own.skin {
                        entry.insert("skin".to_owned(), json!(skin));
                        shapes.joints = shapes.joints.max(joints);
                    }
                    if !own.channels.is_empty() {
                        shapes.faces.push((place, own.channels.clone()));
                    }
                }
            }
        }
        entries.push(Value::Object(entry));
    }
    for entry in entries {
        out.push("nodes", entry);
    }
    let tops: Vec<usize> = scene
        .root_node
        .children
        .iter()
        .filter_map(|it| nodes.place(it))
        .collect();
    out.push("scenes", json!({"nodes": tops}));

    if simpler > 0 {
        notes.push(format!(
            "{} left out: games make their own",
            counted(simpler, "simpler version", "simpler versions")
        ));
    }
    if hidden > 0 {
        notes.push(format!(
            "{} left out that the file hides",
            counted(hidden, "surface", "surfaces")
        ));
    }
    for (count, one, many) in [
        (scene.lights.len(), "lamp", "lamps"),
        (scene.cameras.len(), "camera", "cameras"),
        (
            scene.nurbs_surfaces.len(),
            "smooth (NURBS) surface",
            "smooth (NURBS) surfaces",
        ),
        (
            scene.line_curves.len() + scene.nurbs_curves.len(),
            "line",
            "lines",
        ),
    ] {
        if count > 0 {
            notes.push(format!("{} left out", counted(count, one, many)));
        }
    }
    shapes
}

pub fn counted(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// Whether the node, or one around it, is a version for the distance.
fn is_simpler(node: &Node) -> bool {
    let mut node = node;
    while let Some(parent) = &node.parent {
        let group = (parent.all_attribs.iter()).any(|it| it.type_ == ufbx::ElementType::LodGroup);
        if group
            && parent
                .children
                .iter()
                .position(|it| it.element.typed_id == node.element.typed_id)
                > Some(0)
        {
            return true;
        }
        node = parent;
    }
    false
}

/// A mesh in the new file.
struct Made {
    mesh: usize,
    triangles: usize,
    skin: Option<(usize, usize)>,
    channels: Vec<u32>,
}

fn surface(
    mesh: &Mesh,
    node: &Node,
    nodes: &Nodes,
    materials: &mut Materials,
    out: &mut File,
    notes: &mut Vec<String>,
) -> Option<Made> {
    let name = if mesh.element.name.is_empty() {
        &node.element.name
    } else {
        &mesh.element.name
    };
    if mesh.skin_deformers.len() > 1 {
        notes.push(format!(
            "{name}: only the first of {} skeletons moves it",
            mesh.skin_deformers.len()
        ));
    }
    if !mesh.cache_deformers.is_empty() {
        notes.push(format!(
            "{name}: movements that are stored point by point are left out"
        ));
    }
    let skin = mesh.skin_deformers.iter().next();
    let holds = skin.map(|skin| Holds::new(skin, node, nodes, mesh.num_vertices));
    let faces = channels(mesh, name, notes);
    let mut primitives = Vec::new();
    let mut triangles = 0;
    for part in &mesh.material_parts {
        let filled = corners(mesh, &part.face_indices);
        if filled.indices.is_empty() {
            continue;
        }
        triangles += filled.indices.len() / 3;
        let mut fields = Map::new();
        let mut put = |name: &str, accessor: usize| fields.insert(name.to_owned(), json!(accessor));
        let each = |of: &dyn Fn(&Corner) -> [f32; 3]| {
            filled.corners.iter().flat_map(of).collect::<Vec<f32>>()
        };
        put(
            "POSITION",
            out.floats(
                &each(&|c| three(mesh.vertices[c.point as usize])),
                Of::Three,
                true,
            ),
        );
        put(
            "NORMAL",
            out.floats(&each(&|c| c.normal.map(f32::from_bits)), Of::Three, true),
        );
        for set in 0..mesh.uv_sets.len().min(2) {
            let uv: Vec<f32> = filled
                .corners
                .iter()
                .flat_map(|c| c.picture[set].map(f32::from_bits))
                .collect();
            put(&format!("TEXCOORD_{set}"), out.floats(&uv, Of::Two, true));
        }
        if mesh.vertex_color.exists && filled.corners.iter().any(|c| c.color != [255; 4]) {
            let colors: Vec<[u16; 4]> = (filled.corners.iter())
                .map(|c| c.color.map(|v| u16::from(v) * 257))
                .collect();
            put("COLOR_0", out.fours(&colors, true));
        }
        if let Some(holds) = &holds {
            let of = |k: usize| {
                filled
                    .corners
                    .iter()
                    .map(|c| {
                        [
                            holds.joints[c.point as usize],
                            holds.shares[c.point as usize],
                        ][k]
                    })
                    .collect::<Vec<_>>()
            };
            put("JOINTS_0", out.fours(&of(0), false));
            put("WEIGHTS_0", out.fours(&of(1), true));
        }
        let mut primitive = json!({"attributes": fields, "indices": out.indices(&filled.indices)});
        if let Some(material) = node
            .materials
            .get(part.index as usize)
            .or_else(|| mesh.materials.get(part.index as usize))
        {
            primitive["material"] = json!(materials.place(material));
        }
        let targets: Vec<Value> = faces
            .iter()
            .map(|face| face.write(&filled.corners, mesh, out))
            .collect();
        if !targets.is_empty() {
            primitive["targets"] = json!(targets);
        }
        primitives.push(primitive);
    }
    if primitives.is_empty() {
        return None;
    }
    let mut entry = json!({"name": &**name, "primitives": primitives});
    if !faces.is_empty() {
        entry["weights"] = json!(faces.iter().map(|face| face.share).collect::<Vec<_>>());
        entry["extras"] =
            json!({"targetNames": faces.iter().map(|face| face.name.as_str()).collect::<Vec<_>>()});
    }
    Some(Made {
        mesh: out.push("meshes", entry),
        triangles,
        skin: holds.map(|holds| holds.write(out)),
        channels: faces.iter().map(|face| face.channel).collect(),
    })
}

/// The triangles of these faces, with the same corner only once.
fn corners(mesh: &Mesh, faces: &[u32]) -> Part {
    let mut part = Part::default();
    let mut triangles = Vec::new();
    let sets = &mesh.uv_sets;
    for face in faces {
        let face = mesh.faces[*face as usize];
        let count = ufbx::triangulate_face_vec(&mut triangles, mesh, face) as usize * 3;
        for index in &triangles[..count] {
            let index = *index as usize;
            let normal = three(ufbx::get_vertex_vec3(&mesh.vertex_normal, index));
            let mut picture = [[0; 2]; 2];
            for (own, set) in picture.iter_mut().zip(sets) {
                let uv = ufbx::get_vertex_vec2(&set.vertex_uv, index);
                // Pictures start at the top here. The sum with zero makes one of the two zeros of the other.
                *own = [uv.x as f32 + 0.0, 1.0 - uv.y as f32].map(f32::to_bits);
            }
            let color = if mesh.vertex_color.exists {
                let c = ufbx::get_vertex_vec4(&mesh.vertex_color, index);
                [c.x, c.y, c.z, c.w].map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
            } else {
                [255; 4]
            };
            let corner = Corner {
                point: mesh.vertex_indices[index],
                normal: normal.map(|v| (v + 0.0).to_bits()),
                picture,
                color,
            };
            let next = part.corners.len() as u32;
            let at = *part.known.entry(corner).or_insert(next);
            if at == next {
                part.corners.push(corner);
            }
            part.indices.push(at);
        }
    }
    part
}

/// Which joints hold each point, and how firmly.
struct Holds {
    joints: Vec<[u16; 4]>,
    shares: Vec<[u16; 4]>,
    list: Vec<usize>,
    /// From where the skin rests into each joint.
    back: Vec<f32>,
}

impl Holds {
    fn new(skin: &ufbx::SkinDeformer, node: &Node, nodes: &Nodes, points: usize) -> Self {
        let mut out = Self {
            joints: vec![[0; 4]; points],
            shares: vec![[0; 4]; points],
            list: Vec::new(),
            back: Vec::new(),
        };
        // A part of the skeleton can be used twice, and can lack its joint.
        let mut places = Vec::new();
        for cluster in &skin.clusters {
            let joint = cluster
                .bone_node
                .as_ref()
                .and_then(|bone| nodes.place(bone));
            places.push(joint.map(|joint| out.joint(joint, &cluster.geometry_to_bone)));
        }
        for point in 0..points {
            let mut held: Vec<(u16, f64)> = Vec::new();
            if let Some(vertex) = skin.vertices.get(point) {
                let first = vertex.weight_begin as usize;
                let weights = skin.weights.iter().skip(first);
                for weight in weights.take(vertex.num_weights as usize) {
                    if let Some(Some(joint)) = places.get(weight.cluster_index as usize) {
                        held.push((*joint, weight.weight));
                    }
                }
            }
            held.retain(|it| it.1 > 0.0);
            held.sort_by(|a, b| b.1.total_cmp(&a.1));
            held.truncate(4);
            if held.is_empty() {
                // Nothing holds it, so it goes with the node.
                if let Some(own) = nodes.place(node) {
                    held.push((out.joint(own, &node.geometry_to_node), 1.0));
                }
            }
            let sum: f64 = held.iter().map(|it| it.1).sum();
            let mut left = 65535;
            for (k, (joint, weight)) in held.iter().enumerate().rev() {
                // The largest gets what rounding leaves, so that all of them are one.
                let share = if k == 0 {
                    left
                } else {
                    ((weight / sum) * 65535.0).round() as u16
                };
                left -= share;
                (out.joints[point][k], out.shares[point][k]) = (*joint, share);
            }
        }
        out
    }

    fn joint(&mut self, node: usize, back: &Matrix) -> u16 {
        let back = columns(back);
        let same = |k: &usize| self.list[*k] == node && self.back[k * 16..][..16] == back;
        let known = (0..self.list.len()).find(same);
        known.unwrap_or_else(|| {
            self.list.push(node);
            self.back.extend(back);
            self.list.len() - 1
        }) as u16
    }

    fn write(self, out: &mut File) -> (usize, usize) {
        let back = out.floats(&self.back, Of::Matrix, false);
        let count = self.list.len();
        (
            out.push(
                "skins",
                json!({"joints": self.list, "inverseBindMatrices": back}),
            ),
            count,
        )
    }
}

fn columns(m: &Matrix) -> [f32; 16] {
    [
        m.m00, m.m10, m.m20, 0.0, m.m01, m.m11, m.m21, 0.0, m.m02, m.m12, m.m22, 0.0, m.m03, m.m13,
        m.m23, 1.0,
    ]
    .map(number)
}

/// A shape that a face can take.
struct Face<'a> {
    name: String,
    channel: u32,
    share: f32,
    shape: &'a ufbx::BlendShape,
}

/// The shapes that something moves or could move.
fn channels<'a>(mesh: &'a Mesh, name: &str, notes: &mut Vec<String>) -> Vec<Face<'a>> {
    let mut out = Vec::new();
    let mut between = 0;
    for channel in mesh.blend_deformers.iter().flat_map(|it| &it.channels) {
        // The last one is the whole shape, others are steps on the way.
        let Some(last) = channel.keyframes.last() else {
            continue;
        };
        between += channel.keyframes.len() - 1;
        out.push(Face {
            name: channel.element.name.to_string(),
            channel: channel.element.element_id,
            share: channel.weight as f32,
            shape: channel.target_shape.as_ref().map_or(&*last.shape, |it| it),
        });
    }
    if between > 0 {
        notes.push(format!(
            "{name}: {} between face shapes left out",
            counted(between, "step", "steps")
        ));
    }
    out
}

impl Face<'_> {
    fn write(&self, corners: &[Corner], mesh: &Mesh, out: &mut File) -> Value {
        let mut far = vec![[0.0_f32; 3]; mesh.num_vertices];
        let mut turned = Vec::new();
        for (k, point) in self.shape.offset_vertices.iter().enumerate() {
            if let Some(far) = far.get_mut(*point as usize) {
                *far = three(self.shape.position_offsets[k]);
            }
        }
        if !self.shape.normal_offsets.is_empty() {
            turned = vec![[0.0_f32; 3]; mesh.num_vertices];
            for (k, point) in self.shape.offset_vertices.iter().enumerate() {
                if let Some(turned) = turned.get_mut(*point as usize) {
                    *turned = three(self.shape.normal_offsets[k]);
                }
            }
        }
        let mut target = Map::new();
        for (name, list) in [("POSITION", far), ("NORMAL", turned)] {
            if !list.is_empty() {
                let each: Vec<f32> = corners
                    .iter()
                    .flat_map(|c| list[c.point as usize])
                    .collect();
                target.insert(name.to_owned(), json!(out.floats(&each, Of::Three, true)));
            }
        }
        Value::Object(target)
    }
}
