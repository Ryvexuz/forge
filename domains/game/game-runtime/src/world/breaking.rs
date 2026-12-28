//! Models that come apart. A `breakable` line is a recipe: the model is cut by it when the level
//! loads, beside the game. The pieces are drawn as one model in which every piece is a joint, so
//! that a broken wall is drawn like a figure that moves.
//!
//! Until something hits it hard enough, a breakable entity is an ordinary body. After that
//! [`Breaking`] has a body for every part that still holds together.

mod burst;
mod preview;
mod shared;

use burst::Burst;
pub use preview::{CutLine, CutPreview, Cuts};
pub use shared::{Blast, News, Outline};

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::sync::Arc;

use destruction_kit::{
    Anchor, Axis, Breakable as Cut, Cause, Destruction, Fractured, Material, Mesh, Pattern,
    Settings, Shells,
};
use foundation::hash::Fnv1a64Hasher;
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_physics::{BodyState, ContactEvent, Id, Layer, World as Physics};
use game_script::EntityId;
use live_link::level_document::{Body, BreakPattern, Breakable, Components, Held};
use scene::gltf::{
    GlbDocument, GlbImage, GlbMaterial, GlbMesh, GlbNode, GlbPlace, GlbPrimitive, GlbSampler,
    GlbSkin, GlbTextureInfo, GlbTextureTransform,
};

use super::models::{Model, Rows};

/// The bodies of parts have ids from here on. No entity has one.
pub const FIRST_PART: Id = 1 << 60;
/// Smaller pieces hold together so much better than the large ones they make up.
const FINER: f32 = 2.5;
/// Blows closing slower than this are pushes, in metres per second.
const BLOW: f32 = 0.5;
/// What crumbs collide with: everything but characters, who would stumble over other ones on each
/// computer.
pub const CRUMBS: Layer = Layer(1);
pub const CHARACTERS: Layer = Layer(2);
/// The slot of faces that cutting lays open.
const INSIDE: u32 = u32::MAX;
/// Threads that cut one model. The pieces are the same with any number.
const THREADS: usize = 2;

/// Everything that decides into which pieces a model breaks.
#[derive(Clone, Debug, PartialEq)]
pub struct Recipe {
    pub breakable: Breakable,
    /// The size of the entity in the world.
    pub scale: Vec3,
    /// Of what falls. What stands weighs what its density says.
    mass: Option<f32>,
    friction: f32,
    bounce: f32,
}

impl Recipe {
    pub fn of(parts: &Components, scale: Vec3) -> Option<Self> {
        let breakable = parts.breakable.as_ref()?;
        let collider = parts.collider.as_ref()?;
        parts.model.as_ref()?;
        let mass = match collider.body {
            Body::Static => None,
            Body::Dynamic { mass } => Some(mass),
            _ => return None,
        };
        Some(Self {
            breakable: Breakable {
                // These do not change the pieces.
                dust: None,
                sound: None,
                ..breakable.clone()
            },
            scale,
            mass,
            friction: collider.friction,
            bounce: collider.bounce,
        })
    }

    /// What the cut `model` is called among the models. No asset has such a name.
    pub fn name(&self, model: &str) -> String {
        let mut text = String::new();
        let _ = write!(text, "{self:?}");
        let mut hash = Fnv1a64Hasher::new();
        hash.update(text.as_bytes());
        format!("{model}\u{3}{:016x}", hash.finish())
    }
}

/// A model in pieces.
#[derive(Debug)]
pub struct Pieces {
    pub cut: Arc<Cut>,
    /// For every piece, the joints of the model that belong to it. Pieces are made of smaller ones,
    /// and only the smallest are joints.
    joints: Vec<Vec<u16>>,
    /// Where each joint is in the unbroken model.
    middles: Vec<Vec3>,
    /// Weaker blows do nothing, in newton seconds.
    threshold: f32,
}

/// A triangle of the model: which part of which mesh it is from, and its corners there.
struct Origin {
    group: usize,
    corners: [usize; 3],
}

/// The triangles of a mesh with one material, placed in the model.
struct Group<'a> {
    from: &'a GlbPrimitive,
    tangents: Vec<[f32; 4]>,
}

/// Cuts a model. `picture` is the file for the faces inside.
pub fn cook(model: &Model, recipe: &Recipe, picture: Option<Vec<u8>>) -> Result<Model, String> {
    let (mesh, origins, groups) = flatten(&model.document, recipe.scale);
    if origins.is_empty() {
        return Err("it has no triangles to break".to_owned());
    }
    let (low, high) = around(mesh.positions.iter().copied());
    let breakable = &recipe.breakable;
    let made = fracture(&mesh, recipe)?;
    let mut shape = made.shape;
    if let Some(mass) = recipe.mass {
        weigh(&mut shape, f64::from(mass));
    }

    let leaves: Vec<usize> = shape.leaves().collect();
    if leaves.len() > usize::from(u16::MAX) {
        return Err(format!("it breaks into {} pieces", leaves.len()));
    }
    let mut joints = vec![Vec::new(); shape.pieces.len()];
    for (joint, &leaf) in leaves.iter().enumerate() {
        let mut at = Some(leaf);
        while let Some(piece) = at {
            joints[piece].push(joint as u16);
            at = shape.pieces[piece].parent;
        }
    }
    let single = |p: [f64; 3]| Vec3::from_array(p.map(|v| v as f32));
    let middles: Vec<Vec3> = leaves
        .iter()
        .map(|&leaf| single(shape.pieces[leaf].mass.centroid))
        .collect();

    let mut drawing = Drawing::new(&groups);
    for (joint, &leaf) in leaves.iter().enumerate() {
        drawing.add_piece(joint as u16, &shape.pieces[leaf].mesh, &mesh, &origins);
    }
    for &sticker in &made.left_out {
        let corners = mesh.triangles[sticker].map(|i| mesh.positions[i as usize]);
        let middle = (corners[0] + corners[1] + corners[2]) * (1.0 / 3.0);
        let away = |joint: &usize| (middles[*joint] - middle).length();
        let nearest = (0..leaves.len()).min_by(|a, b| away(a).total_cmp(&away(b)));
        drawing.add_whole(nearest.unwrap_or(0) as u16, sticker, &mesh, &origins);
    }
    let document = drawing.finish(&model.document, breakable, picture, leaves.len());

    let material = material(recipe, &shape, made.several);
    let threshold = material.threshold;
    let anchor = anchor(breakable.held, low, high);
    let mut out = Model::to_look_at(document);
    out.pieces = Some(Pieces {
        cut: Arc::new(Cut::new(shape, material, &anchor)),
        joints,
        middles,
        threshold,
    });
    Ok(out)
}

fn fracture(mesh: &Mesh, recipe: &Recipe) -> Result<Shells, String> {
    let (low, high) = around(mesh.positions.iter().copied());
    let settings = Settings {
        levels: patterns(&recipe.breakable, low, high),
        density: recipe.breakable.density,
        inner_material: INSIDE,
        uv_scale: 1.0,
        threads: THREADS,
    };
    let made = Fractured::of_model(mesh, &settings);
    made.map_err(|error| format!("it cannot break: {error}"))
}

/// The whole model as one mesh at its size in the world. The material slot of a triangle is its
/// number, so that every piece knows where its surface is from.
fn flatten(document: &GlbDocument, scale: Vec3) -> (Mesh, Vec<Origin>, Vec<Group<'_>>) {
    type Matrix = [[f64; 4]; 4];
    let mut out = Mesh::default();
    let mut origins = Vec::new();
    let mut groups = Vec::new();
    let size = scale.to_array().map(f64::from);
    let sized = |mut m: Matrix| {
        for (row, factor) in m.iter_mut().zip(size) {
            *row = row.map(|v| v * factor);
        }
        m
    };
    let times = |a: &Matrix, b: &Matrix| -> Matrix {
        std::array::from_fn(|r| {
            std::array::from_fn(|c| (0..4).map(|k| a[r][k] * b[k][c]).sum::<f64>())
        })
    };
    for (at, node) in document.nodes.iter().enumerate() {
        let Some(mesh) = node.mesh.and_then(|mesh| document.meshes.get(mesh)) else {
            continue;
        };
        if document.shown.get(at) == Some(&false) {
            continue;
        }
        // What hangs on a skeleton is where its joints put it at rest.
        let bones: Vec<Matrix> = node
            .skin
            .and_then(|skin| document.skins.get(skin))
            .map(|skin| {
                let joints = skin.joints.iter().zip(&skin.inverse_bind);
                joints
                    .filter_map(|(&joint, bind)| {
                        Some(sized(times(&document.nodes.get(joint)?.world_matrix, bind)))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let still = sized(node.world_matrix);
        for part in &mesh.primitives {
            let matrix = |i: usize| -> Matrix {
                let (Some(held), Some(weights)) = (part.joints.get(i), part.weights.get(i)) else {
                    return still;
                };
                if bones.is_empty() {
                    return still;
                }
                let mut sum = [[0.0; 4]; 4];
                let total: f32 = weights.iter().sum();
                for (&joint, &weight) in held.iter().zip(weights) {
                    let Some(bone) = bones.get(usize::from(joint)) else {
                        continue;
                    };
                    let weight = f64::from(weight / total.max(f32::MIN_POSITIVE));
                    for (row, from) in sum.iter_mut().zip(bone) {
                        for (v, f) in row.iter_mut().zip(from) {
                            *v += f * weight;
                        }
                    }
                }
                sum
            };
            let base = out.positions.len() as u32;
            let mut tangents = Vec::with_capacity(part.tangents.len());
            let mut mirrored = false;
            for (i, position) in part.positions.iter().enumerate() {
                let m = matrix(i);
                let axes: [DVec3; 3] =
                    std::array::from_fn(|c| DVec3::new(m[0][c], m[1][c], m[2][c]));
                let [x, y, z] = position.map(f64::from);
                let moved = DVec3::new(m[0][3], m[1][3], m[2][3]);
                let turn = |[x, y, z]: [f64; 3]| axes[0] * x + axes[1] * y + axes[2] * z;
                out.positions.push(single(turn([x, y, z]) + moved));
                let volume = axes[0].dot(axes[1].cross(axes[2]));
                mirrored = volume < 0.0;
                // Normals go by the inverse transpose, which these are, up to their length.
                let across = [
                    axes[1].cross(axes[2]),
                    axes[2].cross(axes[0]),
                    axes[0].cross(axes[1]),
                ];
                let normal = part.normals.get(i).copied().unwrap_or([0.0; 3]);
                let [x, y, z] = normal.map(f64::from);
                let normal = (across[0] * x + across[1] * y + across[2] * z) * volume.signum();
                out.normals.push(single(unit(normal)));
                let uv = part.texcoords.get(i).copied();
                out.uvs.push(uv.unwrap_or([0.0; 2]));
                if let Some(&[x, y, z, side]) = part.tangents.get(i) {
                    let way = single(unit(turn([x, y, z].map(f64::from))));
                    let side = if mirrored { -side } else { side };
                    tangents.push([way.x, way.y, way.z, side]);
                }
            }
            for corners in part.indices.as_chunks::<3>().0 {
                if corners.iter().any(|&i| i as usize >= part.positions.len()) {
                    continue;
                }
                let mut corners = *corners;
                if mirrored {
                    corners.swap(1, 2);
                }
                out.materials.push(origins.len() as u32);
                out.triangles.push(corners.map(|i| base + i));
                if part.normals.is_empty() {
                    let [a, b, c] = corners.map(|i| out.positions[(base + i) as usize]);
                    let flat = (b - a).cross(c - a).try_normalize_scaled();
                    for i in corners {
                        out.normals[(base + i) as usize] = flat.unwrap_or(Vec3::Y);
                    }
                }
                origins.push(Origin {
                    group: groups.len(),
                    corners: corners.map(|i| i as usize),
                });
            }
            groups.push(Group {
                from: part,
                tangents,
            });
        }
    }
    (out, origins, groups)
}

fn single(v: DVec3) -> Vec3 {
    Vec3::new(v.x as f32, v.y as f32, v.z as f32)
}

fn wide(v: Vec3) -> DVec3 {
    DVec3::new(v.x.into(), v.y.into(), v.z.into())
}

fn unit(v: DVec3) -> DVec3 {
    v.try_normalize(0.0).unwrap_or(DVec3::Y)
}

fn around(mut points: impl Iterator<Item = Vec3>) -> (Vec3, Vec3) {
    let first = points.next().unwrap_or(Vec3::ZERO);
    points.fold((first, first), |(low, high), p| (low.min(p), high.max(p)))
}

/// The axes from the longest side of a box to the shortest.
fn by_length(low: Vec3, high: Vec3) -> [usize; 3] {
    let size = (high - low).to_array();
    let mut order = [0, 1, 2];
    order.sort_by(|&a, &b| size[b].total_cmp(&size[a]));
    order
}

fn patterns(breakable: &Breakable, low: Vec3, high: Vec3) -> Vec<Pattern> {
    const AXES: [Axis; 3] = [Axis::X, Axis::Y, Axis::Z];
    let seed = u64::from(breakable.seed);
    let sides = by_length(low, high);
    let first = match breakable.pattern {
        BreakPattern::Chunks(pieces) => Pattern::Voronoi {
            pieces: pieces as usize,
            seed,
        },
        BreakPattern::Shards(pieces) => Pattern::Clustered {
            pieces: pieces as usize,
            centre: (low + high) * 0.5,
            radius: (high - low).length() * 0.2,
            seed,
        },
        BreakPattern::Planks { width, length } => Pattern::Planks {
            along: AXES[sides[0]],
            across: AXES[sides[1]],
            width,
            length,
            seed,
        },
        BreakPattern::Bricks(size) => {
            let level = sides.into_iter().find(|&side| side != 1);
            Pattern::Bricks {
                along: AXES[level.unwrap_or(0)],
                up: Axis::Y,
                size: Vec3::from_array(size),
            }
        }
    };
    let mut out = vec![first];
    if breakable.again > 1 {
        out.push(Pattern::Voronoi {
            pieces: breakable.again as usize,
            seed: seed.wrapping_add(1),
        });
    }
    out
}

/// Gives the whole a mass, and every piece its share.
fn weigh(shape: &mut Fractured, mass: f64) {
    let factor = mass / shape.pieces[0].mass.mass.max(f64::MIN_POSITIVE);
    for piece in &mut shape.pieces {
        let of = &mut piece.mass;
        of.mass *= factor;
        for v in of.inertia_about_centroid.as_flattened_mut() {
            *v *= factor;
        }
        for v in &mut of.principal_moments {
            *v *= factor;
        }
    }
}

fn material(recipe: &Recipe, shape: &Fractured, several: bool) -> Material {
    let breakable = &recipe.breakable;
    let (first, finer) = (breakable.strength, breakable.strength * FINER);
    let count = shape.bonds.len().max(1) as f64;
    let area = shape.bonds.iter().map(|bond| bond.area).sum::<f64>() / count;
    let middle = |piece: usize| DVec3::from_array(shape.pieces[piece].mass.centroid);
    let apart = |bond: &destruction_kit::Bond| (middle(bond.a) - middle(bond.b)).length();
    let apart = shape.bonds.iter().map(apart).sum::<f64>() / count;
    let bears = breakable.bears.unwrap_or(f32::INFINITY);
    Material {
        // The joints between the parts of a model come before those that cutting makes.
        strength: match several {
            true => vec![first, first, finer],
            false => vec![first, finer],
        },
        tension: bears,
        shear: bears,
        // Large pieces have their joints further from where they are hit.
        reach: (apart as f32 * 1.5).max(0.5),
        threshold: first * area as f32 * 0.05,
        friction: recipe.friction,
        bounce: recipe.bounce,
        ..Material::default()
    }
}

fn anchor(held: Held, low: Vec3, high: Vec3) -> Anchor {
    let rim = (high - low) * 0.01;
    match held {
        Held::Loose => Anchor::None,
        Held::Bottom => Anchor::Below(low.y + rim.y),
        Held::Top => {
            let from = Vec3::new(low.x, high.y - rim.y, low.z);
            Anchor::Within(vec![(from, high)])
        }
        Held::Edges => {
            // The frame goes around the widest side.
            let [a, b, _] = by_length(low, high);
            let boxes = [a, b].into_iter().flat_map(|side| {
                let (mut first, mut last) = (high.to_array(), low.to_array());
                first[side] = low.to_array()[side] + rim.to_array()[side];
                last[side] = high.to_array()[side] - rim.to_array()[side];
                [
                    (low, Vec3::from_array(first)),
                    (Vec3::from_array(last), high),
                ]
            });
            Anchor::Within(boxes.collect())
        }
    }
}

/// What tells vertices apart: position, normal, both coordinates, colour, tangent and joint.
type Corner = [u32; 19];

#[derive(Default)]
struct Out {
    part: Option<GlbPrimitive>,
    known: HashMap<Corner, u32>,
}

/// One corner of a triangle to draw.
#[derive(Clone, Copy, Default)]
struct Look {
    position: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
    uv_1: [f32; 2],
    color: [f32; 4],
    tangent: [f32; 4],
}

/// Builds the model of the pieces.
struct Drawing<'a> {
    groups: &'a [Group<'a>],
    /// One for each group, and the last for the faces inside.
    out: Vec<Out>,
}

impl<'a> Drawing<'a> {
    fn new(groups: &'a [Group<'a>]) -> Self {
        Self {
            groups,
            out: (0..=groups.len()).map(|_| Out::default()).collect(),
        }
    }

    fn add_piece(&mut self, joint: u16, piece: &Mesh, model: &Mesh, origins: &[Origin]) {
        for (n, corners) in piece.triangles.iter().enumerate() {
            let slot = piece.materials.get(n).copied().unwrap_or(INSIDE);
            let looks = corners.map(|i| {
                let i = i as usize;
                Look {
                    position: piece.positions[i].to_array(),
                    normal: piece.normals.get(i).map_or([0.0; 3], |n| n.to_array()),
                    uv: piece.uvs.get(i).copied().unwrap_or_default(),
                    ..Look::default()
                }
            });
            let Some(origin) = origins.get(slot as usize) else {
                self.add(self.groups.len(), joint, looks);
                continue;
            };
            let triangle = model.triangles[slot as usize].map(|i| model.positions[i as usize]);
            let looks = looks.map(|look| {
                let shares = shares(triangle, Vec3::from_array(look.position));
                self.filled(look, origin, shares)
            });
            self.add(origin.group, joint, looks);
        }
    }

    /// Adds a triangle of the model that belongs to no piece.
    fn add_whole(&mut self, joint: u16, triangle: usize, model: &Mesh, origins: &[Origin]) {
        let origin = &origins[triangle];
        let looks = std::array::from_fn(|corner| {
            let i = model.triangles[triangle][corner] as usize;
            let mut shares = [0.0; 3];
            shares[corner] = 1.0;
            let look = Look {
                position: model.positions[i].to_array(),
                normal: model.normals[i].to_array(),
                uv: model.uvs[i],
                ..Look::default()
            };
            self.filled(look, origin, shares)
        });
        self.add(origin.group, joint, looks);
    }

    /// Adds what cutting does not know about: `shares` of the three corners the surface had there.
    fn filled(&self, mut look: Look, origin: &Origin, shares: [f32; 3]) -> Look {
        fn mix<const N: usize>(
            set: &[[f32; N]],
            corners: [usize; 3],
            shares: [f32; 3],
        ) -> [f32; N] {
            let mut sum = [0.0; N];
            for (corner, share) in corners.into_iter().zip(shares) {
                let value = set.get(corner).copied().unwrap_or([0.0; N]);
                for (s, v) in sum.iter_mut().zip(value) {
                    *s += v * share;
                }
            }
            sum
        }
        let group = &self.groups[origin.group];
        look.uv_1 = mix(&group.from.texcoords_1, origin.corners, shares);
        look.color = mix(&group.from.colors, origin.corners, shares);
        if !group.tangents.is_empty() {
            let mixed = mix(&group.tangents, origin.corners, shares);
            let way = Vec3::new(mixed[0], mixed[1], mixed[2]).try_normalize_scaled();
            let way = way.unwrap_or(Vec3::X);
            look.tangent = [way.x, way.y, way.z, 1_f32.copysign(mixed[3])];
        }
        look
    }

    fn add(&mut self, slot: usize, joint: u16, looks: [Look; 3]) {
        let group = self.groups.get(slot);
        let Out { part, known } = &mut self.out[slot];
        let part = part.get_or_insert_with(|| GlbPrimitive {
            positions: Vec::new(),
            normals: Vec::new(),
            texcoords: Vec::new(),
            texcoords_1: Vec::new(),
            colors: Vec::new(),
            tangents: Vec::new(),
            joints: Vec::new(),
            weights: Vec::new(),
            indices: Vec::new(),
            material: group.and_then(|group| group.from.material),
            morph_targets: Vec::new(),
        });
        for look in looks {
            let mut key: Corner = [0; 19];
            let numbers = (look.position.iter())
                .chain(&look.normal)
                .chain(&look.uv)
                .chain(&look.uv_1)
                .chain(&look.color)
                .chain(&look.tangent);
            for (k, v) in key.iter_mut().zip(numbers) {
                *k = v.to_bits();
            }
            key[18] = u32::from(joint);
            let index = *known.entry(key).or_insert_with(|| {
                part.positions.push(look.position);
                part.normals.push(look.normal);
                part.texcoords.push(look.uv);
                if group.is_some_and(|group| !group.from.texcoords_1.is_empty()) {
                    part.texcoords_1.push(look.uv_1);
                }
                if group.is_some_and(|group| !group.from.colors.is_empty()) {
                    part.colors.push(look.color);
                }
                if group.is_some_and(|group| !group.tangents.is_empty()) {
                    part.tangents.push(look.tangent);
                }
                part.joints.push([joint, 0, 0, 0]);
                part.weights.push([1.0, 0.0, 0.0, 0.0]);
                part.positions.len() as u32 - 1
            });
            part.indices.push(index);
        }
    }

    fn finish(
        self,
        model: &GlbDocument,
        breakable: &Breakable,
        picture: Option<Vec<u8>>,
        joints: usize,
    ) -> GlbDocument {
        let mut materials = model.materials.clone();
        let mut textures = model.textures.clone();
        let mut samplers = model.samplers.clone();
        let mut images = model.images.clone();
        let [r, g, b] = breakable.inside_color;
        let mut inside = GlbMaterial {
            base_color_factor: [r, g, b, 1.0],
            metallic_factor: 0.0,
            roughness_factor: 0.9,
            ..GlbMaterial::default()
        };
        if let Some(data) = picture {
            inside.base_color_texture = Some(GlbTextureInfo {
                index: textures.len(),
                tex_coord: 0,
                transform: GlbTextureTransform::default(),
            });
            textures.push(Some(images.len()));
            samplers.resize(textures.len(), GlbSampler::default());
            images.push(GlbImage {
                name: breakable.inside.clone(),
                mime_type: None,
                uri: None,
                data: data.into(),
            });
        }
        let last = self.out.len() - 1;
        let primitives = self.out.into_iter().enumerate().filter_map(|(slot, out)| {
            let mut part = out.part?;
            if slot == last {
                part.material = Some(materials.len());
            }
            Some(part)
        });
        let mesh = GlbMesh {
            name: None,
            primitives: primitives.collect(),
            morph_weights: Vec::new(),
        };
        materials.push(inside);
        let still: [[f64; 4]; 4] =
            std::array::from_fn(|r| std::array::from_fn(|c| f64::from(u8::from(r == c))));
        let node = |mesh, skin| GlbNode {
            name: None,
            parent: None,
            mesh,
            skin,
            morph_weights: None,
            place: GlbPlace {
                translation: [0.0; 3],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0; 3],
            },
            local_matrix: still,
            world_matrix: still,
        };
        let mut nodes = vec![node(Some(0), Some(0))];
        nodes.extend((0..joints).map(|_| node(None, None)));
        GlbDocument {
            shown: vec![true; nodes.len()],
            nodes,
            meshes: vec![mesh],
            materials,
            textures,
            samplers,
            images,
            skins: vec![GlbSkin {
                name: None,
                joints: (1..=joints).collect(),
                inverse_bind: vec![still; joints],
            }],
            animations: Vec::new(),
            vrm: None,
        }
    }
}

/// How much of each corner of a triangle there is at a point on it.
fn shares(triangle: [Vec3; 3], at: Vec3) -> [f32; 3] {
    let [a, b, c] = triangle.map(wide);
    let (ab, ac, ap) = (b - a, c - a, wide(at) - a);
    let (d00, d01, d11) = (ab.dot(ab), ab.dot(ac), ac.dot(ac));
    let (d20, d21) = (ap.dot(ab), ap.dot(ac));
    let whole = d00 * d11 - d01 * d01;
    if whole.abs() <= f64::MIN_POSITIVE {
        return [1.0, 0.0, 0.0];
    }
    let v = ((d11 * d20 - d01 * d21) / whole).clamp(0.0, 1.0);
    let w = ((d00 * d21 - d01 * d20) / whole).clamp(0.0, 1.0 - v);
    [1.0 - v - w, v, w].map(|share| share as f32)
}

/// Something came apart in this step.
#[derive(Clone, Debug, PartialEq)]
pub struct Broke {
    pub entity: EntityId,
    /// The middle of what broke.
    pub at: Vec3,
    /// Newton seconds behind it.
    pub strength: f32,
    /// Square metres that came apart.
    pub area: f32,
    pub cause: Cause,
    /// How much of all joints has given way so far, from 0 to 1.
    pub share: f32,
    /// The largest faces that came apart, for dust: where, which way they face, and their size.
    pub spots: Vec<(Vec3, Vec3, f32)>,
}

/// How a broken entity is, for a saved game.
#[derive(Clone, Debug, PartialEq)]
pub struct BrokenState {
    /// Which pieces it broke into.
    pub recipe: String,
    pub parts: Arc<[u8]>,
}

fn hash_of(name: &str) -> &str {
    name.rsplit_once('\u{3}').map_or("", |(_, hash)| hash)
}

/// Spots of one object in one step.
const SPOTS: usize = 6;

/// An entity that has pieces.
#[derive(Clone, Debug)]
pub struct Whole {
    /// The name of its pieces among the models.
    name: Arc<str>,
    model: Arc<Model>,
    /// A server decides when it breaks.
    led: bool,
}

#[derive(Debug)]
struct Broken {
    whole: Whole,
    /// The part that counts as the entity: the largest that is held, or else the largest. `None`
    /// when nothing is left.
    main: Option<Id>,
}

impl Whole {
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// What can break in a level, and what has.
pub struct Breaking {
    whole: BTreeMap<EntityId, Whole>,
    broken: BTreeMap<EntityId, Broken>,
    destruction: Destruction,
    /// Where loose parts were a step ago, for pictures between two steps.
    before: BTreeMap<Id, Transform>,
    broke: Vec<Broke>,
    /// The last explosion that reached each broken entity.
    blasts: BTreeMap<EntityId, Blast>,
    /// Pushes for what scripts shattered, once it is in pieces.
    bursts: BTreeMap<EntityId, Burst>,
    /// Where something gave way or was thrown, until others are told.
    fresh: BTreeSet<EntityId>,
}

impl Default for Breaking {
    fn default() -> Self {
        let mut destruction = Destruction::new(FIRST_PART);
        destruction.limits.small_layer = Some(CRUMBS);
        Self {
            whole: BTreeMap::new(),
            broken: BTreeMap::new(),
            destruction,
            before: BTreeMap::new(),
            broke: Vec::new(),
            blasts: BTreeMap::new(),
            bursts: BTreeMap::new(),
            fresh: BTreeSet::new(),
        }
    }
}

impl Breaking {
    /// `led` says that a server decides when it breaks.
    pub fn add(&mut self, id: EntityId, name: &str, model: Arc<Model>, led: bool) {
        let name = name.into();
        self.whole.insert(id, Whole { name, model, led });
    }

    /// The pieces of an entity that is whole, for [`Self::give`].
    pub fn take(&mut self, id: EntityId) -> Option<Whole> {
        self.whole.remove(&id)
    }

    pub fn give(&mut self, id: EntityId, whole: Whole) {
        self.whole.insert(id, whole);
    }

    /// Whether a server decides when an entity breaks.
    pub fn is_led(&self, id: EntityId) -> bool {
        self.whole.get(&id).is_some_and(|whole| whole.led)
    }

    /// Forgets an entity. Returns whether its body went with it.
    pub fn remove(&mut self, id: EntityId, physics: &mut Physics) -> bool {
        self.whole.remove(&id);
        self.blasts.remove(&id);
        self.bursts.remove(&id);
        self.fresh.remove(&id);
        // It is there: both lists change together.
        self.broken.remove(&id).is_some() && self.destruction.remove(physics, id).is_ok()
    }

    /// Loose parts smaller than this, in cubic metres, are crumbs. They do not lie about for long.
    fn crumb(&self) -> f64 {
        f64::from(self.destruction.limits.small_size).powi(3)
    }

    pub fn name(&self, id: EntityId) -> Option<&str> {
        self.whole.get(&id).map(|whole| &*whole.name)
    }

    pub fn is_broken(&self, id: EntityId) -> bool {
        self.broken.contains_key(&id)
    }

    /// The body that counts as an entity.
    pub fn body(&self, id: EntityId) -> Option<Id> {
        match self.broken.get(&id) {
            Some(broken) => broken.main,
            None => Some(id),
        }
    }

    /// The entity that a body belongs to.
    pub fn owner(&self, body: Id) -> EntityId {
        self.destruction.object_of(body).unwrap_or(body)
    }

    /// All bodies of broken entities among `ids`, besides these ids themselves.
    pub fn with_parts(&self, ids: &[EntityId], physics: &Physics) -> Vec<Id> {
        let mut out = ids.to_vec();
        if ids.iter().any(|id| self.is_broken(*id)) {
            let parts = self.destruction.clusters(physics);
            out.extend(parts.filter(|p| ids.contains(&p.object)).map(|p| p.body));
        }
        out
    }

    /// The entity that a touch is reported for. Debris is nobody.
    fn touched(&self, body: Id, held: &BTreeSet<Id>) -> Option<EntityId> {
        let Some(object) = self.destruction.object_of(body) else {
            return Some(body);
        };
        let main = self.broken.get(&object)?.main;
        (main == Some(body) || held.contains(&body)).then_some(object)
    }

    /// Who touched whom, with parts as their entities.
    pub fn touches(&self, physics: &Physics) -> Vec<(ContactEvent, EntityId, EntityId)> {
        let events = physics.events().iter();
        if self.broken.is_empty() {
            return events
                .map(|event| (*event, event.pair().0, event.pair().1))
                .collect();
        }
        let parts = self.destruction.clusters(physics);
        let held: BTreeSet<Id> = parts.filter(|p| p.anchored).map(|p| p.body).collect();
        events
            .filter_map(|event| {
                let (a, b) = event.pair();
                let (a, b) = (self.touched(a, &held)?, self.touched(b, &held)?);
                (a != b).then_some((*event, a, b))
            })
            .collect()
    }

    /// All parts that nothing holds.
    pub fn falling<'a>(&'a self, physics: &'a Physics) -> impl Iterator<Item = BodyState> + 'a {
        let parts = self.destruction.clusters(physics);
        let loose = parts.filter(|part| !part.anchored);
        loose.filter_map(|part| physics.body(part.body))
    }

    /// Before a step: remembers where the loose parts are.
    pub fn begin_step(&mut self, physics: &Physics) {
        self.before.clear();
        if !self.broken.is_empty() {
            let parts = self.destruction.clusters(physics);
            let loose = parts.filter(|p| !p.anchored);
            self.before.extend(loose.map(|p| (p.body, p.transform)));
        }
    }

    /// After a step: lets what was hit hard enough come apart.
    pub fn step(&mut self, physics: &mut Physics, seconds: f32) -> Result<(), String> {
        let mut blows = Vec::new();
        for event in physics.events() {
            if let ContactEvent::Begin {
                a,
                b,
                sensor: false,
                point,
                impulse,
                closing,
                ..
            } = *event
                && closing >= BLOW
                && !self.whole.is_empty()
            {
                for id in [a, b] {
                    let whole = self.whole.get(&id).filter(|whole| !whole.led);
                    let whole = whole.filter(|_| !self.is_broken(id));
                    let pieces = whole.and_then(|whole| whole.model.pieces.as_ref());
                    if pieces.is_some_and(|pieces| impulse >= pieces.threshold) {
                        blows.push((id, point, impulse));
                    }
                }
            }
        }
        for (id, at, impulse) in blows {
            self.crack(id, physics)?;
            self.destruction
                .strike(id, at, impulse, None, Cause::Impact);
        }
        if self.broken.is_empty() {
            return Ok(());
        }
        let updated = self.destruction.update(physics, seconds);
        updated.map_err(|e| format!("something that breaks: {e}"))?;
        self.burst(physics)?;
        self.report();
        // What waited for its turn comes apart in a later step than it broke.
        let apart = !self.destruction.came_apart().is_empty();
        self.fresh.extend(self.destruction.came_apart());
        if apart
            || !self.destruction.breaks().is_empty()
            || !self.destruction.removed().is_empty()
        {
            self.choose_main(physics);
        }
        Ok(())
    }

    /// Puts the pieces of an entity in the place of its body, still joined.
    fn crack(&mut self, id: EntityId, physics: &mut Physics) -> Result<(), String> {
        if self.is_broken(id) {
            return Ok(());
        }
        let wrong = |e: game_physics::Error| format!("entity {id} cannot break: {e}");
        let Some(whole) = self.whole.get(&id).cloned() else {
            return Err(format!("entity {id} is not breakable"));
        };
        let Some(pieces) = &whole.model.pieces else {
            return Err(format!("entity {id} has no pieces"));
        };
        let state = physics.body(id);
        let state = state.ok_or_else(|| format!("entity {id} has no body"))?;
        physics.remove(id).map_err(wrong)?;
        let at = state.transform;
        let added =
            self.destruction
                .add(physics, id, pieces.cut.clone(), at.translation, at.rotation);
        added.map_err(wrong)?;
        let parts = self.destruction.clusters(physics);
        let mine: Vec<(Id, bool)> = parts
            .filter(|p| p.object == id)
            .map(|p| (p.body, p.anchored))
            .collect();
        for (body, _) in mine.iter().filter(|(_, anchored)| !anchored) {
            let set = physics.set_velocity(*body, state.velocity);
            set.map_err(wrong)?;
            let set = physics.set_angular_velocity(*body, state.angular_velocity);
            set.map_err(wrong)?;
        }
        self.broken.insert(id, Broken { whole, main: None });
        self.choose_main(physics);
        Ok(())
    }

    fn choose_main(&mut self, physics: &Physics) {
        let mut best: BTreeMap<EntityId, (bool, f64, Id)> = BTreeMap::new();
        for part in self.destruction.clusters(physics) {
            let mass = self.destruction.mass_of(part.body).map_or(0.0, |m| m.mass);
            let entry = best.entry(part.object).or_insert((false, -1.0, 0));
            // Among equals the first stays, so that it does not change back and forth.
            if (part.anchored, mass) > (entry.0, entry.1) {
                *entry = (part.anchored, mass, part.body);
            }
        }
        for (id, broken) in &mut self.broken {
            if broken.whole.led {
                // The server says which it is.
                let there = |body: &Id| self.destruction.object_of(*body).is_some();
                broken.main = broken.main.filter(there);
            } else {
                broken.main = best.get(id).map(|(_, _, body)| *body);
            }
        }
    }

    fn report(&mut self) {
        let mut spots: BTreeMap<EntityId, Vec<(Vec3, Vec3, f32)>> = BTreeMap::new();
        for event in self.destruction.breaks() {
            let list = spots.entry(event.object).or_default();
            list.push((event.position, event.normal, event.area));
        }
        for event in self.destruction.sounds() {
            self.fresh.insert(event.object);
            let mut spots = spots.remove(&event.object).unwrap_or_default();
            spots.sort_by(|a, b| b.2.total_cmp(&a.2));
            spots.truncate(SPOTS);
            self.broke.push(Broke {
                entity: event.object,
                at: event.position,
                strength: event.strength,
                area: event.area,
                cause: event.cause,
                share: self.destruction.broken_share(event.object).unwrap_or(1.0),
                spots,
            });
        }
    }

    /// The entities of which a part came apart in the last step. That can be
    /// steps after it broke.
    pub fn came_apart(&self) -> impl Iterator<Item = EntityId> + '_ {
        self.destruction.came_apart().iter().copied()
    }

    /// What came apart since it was last taken.
    pub fn broke(&self) -> &[Broke] {
        &self.broke
    }

    /// What came apart since the last call.
    pub fn take_broke(&mut self) -> Vec<Broke> {
        std::mem::take(&mut self.broke)
    }

    /// Strikes one entity in the next step. `None` breaks it completely. What a server leads is
    /// left to the server.
    pub fn strike(
        &mut self,
        id: EntityId,
        blow: Option<(Vec3, f32, Option<f32>)>,
        physics: &mut Physics,
    ) -> Result<(), String> {
        if self.is_led(id) {
            return Ok(());
        }
        self.crack(id, physics)?;
        match blow {
            Some((at, impulse, reach)) => {
                let cause = Cause::Script;
                self.destruction.strike(id, at, impulse, reach, cause);
                Ok(())
            }
            None => {
                let shattered = self.destruction.shatter(id);
                shattered.map_err(|e| e.to_string())?;
                self.plan_burst(id, physics);
                Ok(())
            }
        }
    }

    /// An explosion. `near` are the bodies that it reaches.
    pub fn blast(
        &mut self,
        (at, radius): (Vec3, f32),
        (impulse, speed): (f32, f32),
        near: &[Id],
        physics: &mut Physics,
    ) -> Result<(), String> {
        for &id in near {
            let whole = self.whole.get(&id).filter(|whole| !whole.led);
            let whole = whole.filter(|_| !self.is_broken(id));
            let pieces = whole.and_then(|whole| whole.model.pieces.as_ref());
            if pieces.is_some_and(|pieces| impulse >= pieces.threshold) {
                self.crack(id, physics)?;
            }
        }
        if !self.broken.is_empty() {
            self.destruction.blast(at, radius, impulse, speed);
        }
        let reached: BTreeSet<EntityId> = near.iter().map(|&body| self.owner(body)).collect();
        for id in reached {
            if self.is_broken(id) && !self.is_led(id) {
                self.thrown(id, at, radius, speed);
            }
        }
        Ok(())
    }

    /// How much of the joints of an entity has given way, or `None` if it cannot break.
    pub fn share(&self, id: EntityId) -> Option<f32> {
        let broken = self.destruction.broken_share(id);
        broken.or_else(|| self.whole.contains_key(&id).then_some(0.0))
    }

    /// The parts of a broken entity that lie or stand still, and are more than crumbs. What stands
    /// keeps its body while pieces come off, so each part says how many are left of it, too: they
    /// only get fewer.
    pub fn resting(&self, id: EntityId, physics: &Physics) -> Vec<(Id, usize)> {
        let parts = self.destruction.clusters(physics);
        let still = |body: Id| physics.body(body).is_some_and(|state| state.sleeping);
        let large = |body: Id| {
            let mass = self.destruction.mass_of(body);
            mass.is_some_and(|mass| mass.volume >= self.crumb())
        };
        parts
            .filter(|p| p.object == id && (p.anchored || still(p.body)) && large(p.body))
            .map(|p| (p.body, p.chunks))
            .collect()
    }

    /// The convex shapes in the world that some parts of a broken entity are made of.
    pub fn hulls(
        &self,
        id: EntityId,
        parts_at_rest: &[(Id, usize)],
        physics: &Physics,
    ) -> Vec<Vec<Vec3>> {
        let Some(pieces) = (self.broken.get(&id)).and_then(|b| b.whole.model.pieces.as_ref())
        else {
            return Vec::new();
        };
        let parts = self.destruction.clusters(physics);
        let mut out = Vec::new();
        let wanted = |body: Id| parts_at_rest.iter().any(|(there, _)| *there == body);
        for part in parts.filter(|p| wanted(p.body)) {
            let at = part.transform;
            let hulls = part.pieces.iter();
            for hull in hulls.flat_map(|&piece| &pieces.cut.shape.pieces[piece].hulls) {
                let there = |&p: &Vec3| at.translation + at.rotation.rotate_vec(p);
                out.push(hull.iter().map(there).collect());
            }
        }
        out
    }

    /// How a broken entity is, to put it back later. `None` while it is whole.
    pub fn state(&self, id: EntityId, physics: &Physics) -> Option<BrokenState> {
        let broken = self.broken.get(&id)?;
        Some(BrokenState {
            recipe: hash_of(&broken.whole.name).to_owned(),
            parts: self.destruction.save(physics, id).ok()?.into(),
        })
    }

    /// Breaks a new entity the way another one was broken. If it has other pieces since, or the
    /// state is damaged, it stays whole, and this returns why.
    pub fn restore(
        &mut self,
        id: EntityId,
        state: &BrokenState,
        physics: &mut Physics,
    ) -> Result<(), String> {
        let whole = self.whole.get(&id).filter(|_| !self.is_broken(id));
        let whole = whole.ok_or("it is not breakable")?.clone();
        let pieces = whole.model.pieces.as_ref().ok_or("it has no pieces")?;
        if hash_of(&whole.name) != state.recipe {
            return Err("it breaks into other pieces now".to_owned());
        }
        let cut = pieces.cut.clone();
        let restored = self.destruction.restore(physics, id, cut, &state.parts);
        restored.map_err(|e| e.to_string())?;
        // Both are there for a moment, and nothing moves in it.
        physics.remove(id).map_err(|e| e.to_string())?;
        self.broken.insert(id, Broken { whole, main: None });
        self.choose_main(physics);
        Ok(())
    }

    /// Entities that came apart as models with a joint for each piece. The rows go from the pieces
    /// to the world. `part` is how far the picture is between the last two steps. What only has
    /// cracks is left out: it still looks as it always did.
    pub fn shown<'a>(
        &'a self,
        physics: &'a Physics,
        part: f32,
    ) -> BTreeMap<EntityId, (&'a str, Vec<Rows>)> {
        let mut out = BTreeMap::new();
        for (&id, broken) in &self.broken {
            // What is gone has no size.
            let count = (broken.whole.model.pieces.as_ref()).map_or(0, |p| p.middles.len());
            out.insert(id, (&*broken.whole.name, vec![[[0.0; 4]; 3]; count]));
        }
        if out.is_empty() {
            return out;
        }
        let mut cracked = Vec::new();
        for view in self.destruction.clusters(physics) {
            let Some(pieces) = (self.broken.get(&view.object))
                .and_then(|broken| broken.whole.model.pieces.as_ref())
            else {
                continue;
            };
            let Some((_, rows)) = out.get_mut(&view.object) else {
                continue;
            };
            let mine = view.pieces.iter().map(|&piece| pieces.joints[piece].len());
            if view.opacity >= 1.0 && mine.sum::<usize>() == rows.len() {
                cracked.push(view.object);
                continue;
            }
            let now = view.transform;
            let at = match self.before.get(&view.body) {
                Some(before) if *before != now => between(*before, now, part),
                _ => now,
            };
            let whole = rows_of(at.rotation, at.translation, 1.0);
            for &joint in view.pieces.iter().flat_map(|&piece| &pieces.joints[piece]) {
                let joint = usize::from(joint);
                rows[joint] = if view.opacity >= 1.0 {
                    whole
                } else {
                    // Debris shrinks away.
                    let size = view.opacity.max(0.0);
                    let middle = at.rotation.rotate_vec(pieces.middles[joint]);
                    let moved = at.translation + middle * (1.0 - size);
                    rows_of(at.rotation, moved, size)
                };
            }
        }
        for id in cracked {
            out.remove(&id);
        }
        out
    }
}

fn between(from: Transform, to: Transform, part: f32) -> Transform {
    Transform::new(
        from.translation + (to.translation - from.translation) * part,
        from.rotation.slerp(to.rotation, part),
        to.scale,
    )
}

fn rows_of(turn: Quat, at: Vec3, size: f32) -> Rows {
    let [x, y, z] = [Vec3::X, Vec3::Y, Vec3::Z].map(|axis| turn.rotate_vec(axis) * size);
    [
        [x.x, y.x, z.x, at.x],
        [x.y, y.y, z.y, at.y],
        [x.z, y.z, z.z, at.z],
    ]
}
