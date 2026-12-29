//! What stands in for parts of the world that are too far away to be loaded: for each square one
//! model with few triangles and plain colours, made from the models of what is there.
//!
//! They are made beside the game, one after another, the nearest first. What is small is left out,
//! and so is what only scripts know. A stand-in is drawn while its part is not completely loaded.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_script::EntityId;
use live_link::level_document::{Parts, ResolvedEntity};
use mediaio::image::SampleFormat;
use mediaio::limits::DecodeLimits;
use mediaio::{jpeg::decode_jpeg, png::decode_png};
use scene::gltf::{GlbDocument, GlbMaterial, GlbMesh, GlbNode, GlbPlace, GlbPrimitive};

use super::crew::Task;
use super::map::{Area, Cell, Home, Map, places};
use super::models::{Model, Rows};
use super::state::World;

/// Frames between two looks at what is near.
const LOOK_EVERY: u32 = 6;
/// Triangles that are left of a model.
const LEFT: usize = 120;
/// Triangles that a stand-in may have. The smallest things are left out first.
const MOST: usize = 3_000;
/// Smaller than this at the place where it would be seen first, as a part of the distance, is not
/// worth a triangle.
const TOO_SMALL: f32 = 0.004;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Cell(Cell),
    /// A group that is larger than a square.
    Wide(EntityId),
}

#[derive(Debug)]
struct Stand {
    name: String,
    /// The south-west corner. The model counts from there.
    corner: Vec3,
    /// None if there is nothing to be seen.
    model: Option<Arc<Model>>,
    shown: bool,
}

/// A model with few triangles.
#[derive(Debug, Default)]
struct Thin {
    points: Vec<Vec3>,
    normals: Vec<Vec3>,
    colors: Vec<[f32; 4]>,
    indices: Vec<u32>,
    radius: f32,
}

type Shared = Arc<OnceLock<Thin>>;

#[derive(Debug, Default)]
pub struct Far {
    /// What the level says, if it wants stand-ins.
    parts: Option<Parts>,
    /// Groups of the level by square, and those larger than one.
    cells: BTreeMap<Cell, Vec<EntityId>>,
    wide: Vec<(EntityId, Area)>,
    /// Which layers were on when somebody looked last.
    layers: BTreeMap<String, bool>,
    thin: BTreeMap<String, Shared>,
    stands: BTreeMap<Part, Stand>,
    building: Option<(Part, Task<Option<Model>>)>,
    /// What is still to be made, the nearest last.
    wanted: Vec<Part>,
    frames: u32,
}

impl Far {
    pub fn new(parts: Option<Parts>, map: &Map) -> Self {
        let parts = parts.filter(|parts| parts.far > 0.0);
        let mut out = Self {
            parts,
            ..Self::default()
        };
        if parts.is_some() {
            for (root, group) in map.groups() {
                match group.home {
                    Home::Cell(cell) => out.cells.entry(cell).or_default().push(root),
                    Home::Wide(area) => out.wide.push((root, area)),
                    Home::Always => {}
                }
            }
        }
        out
    }

    /// What can be drawn, by a name that no asset has.
    pub fn models(&self) -> impl Iterator<Item = (&str, &Arc<Model>)> {
        let stands = self.stands.values();
        stands.filter_map(|stand| Some((stand.name.as_str(), stand.model.as_ref()?)))
    }

    /// What is drawn now, and where.
    pub fn shown(&self) -> impl Iterator<Item = (&str, Rows)> {
        let shown = self.stands.values().filter(|stand| stand.shown);
        shown.map(|stand| {
            let Vec3 { x, y, z } = stand.corner;
            let place = [[1.0, 0.0, 0.0, x], [0.0, 1.0, 0.0, y], [0.0, 0.0, 1.0, z]];
            (stand.name.as_str(), place)
        })
    }
}

impl World {
    /// Goes on with the stand-ins, once in each frame.
    pub(super) fn look_far(&mut self) {
        let Some(parts) = self.far.parts else {
            return;
        };
        let done = self.far.building.as_ref().and_then(|(_, task)| task.poll());
        if let Some(model) = done
            && let Some((part, _)) = self.far.building.take()
            && let Some(stand) = self.far.stands.get_mut(&part)
        {
            // Whatever could not be read is reported when somebody comes near.
            stand.model = model.unwrap_or_default().map(Arc::new);
        }
        let mut changed = std::mem::take(&mut self.stream.changed);
        if self.far.layers != self.stream.layers {
            let before = std::mem::replace(&mut self.far.layers, self.stream.layers.clone());
            let now = &self.far.layers;
            let groups = self.level.map.groups().filter(|(_, group)| {
                let layer = group.layer.as_ref();
                layer.is_some_and(|layer| before.get(layer) != now.get(layer))
            });
            changed.extend(groups.map(|(root, _)| root));
        }
        for root in changed {
            self.outdate(root);
        }
        if self.far.frames.is_multiple_of(LOOK_EVERY) {
            self.choose(parts);
        }
        self.far.frames = self.far.frames.wrapping_add(1);
        if self.far.building.is_none()
            && let Some(part) = self.far.wanted.pop()
        {
            self.build(part, parts);
        }
    }

    /// A group is not where it was, so new stand-ins are needed.
    fn outdate(&mut self, root: EntityId) {
        let home = |home: Home| match home {
            Home::Cell(cell) => Some(Part::Cell(cell)),
            Home::Wide(_) => Some(Part::Wide(root)),
            Home::Always => None,
        };
        let first = self.level.map.group(root).map(|group| group.home);
        let now = self.stream.home_of(root);
        for part in [first, now].into_iter().flatten().filter_map(home) {
            self.far.stands.remove(&part);
        }
    }

    /// Finds out which stand-ins are needed and which are drawn.
    fn choose(&mut self, parts: Parts) {
        let reach = parts.far;
        let eye = (self.eye()).map_or(self.level.map.start, |camera| camera.translation);
        let mut near: BTreeMap<Part, f32> = BTreeMap::new();
        for cell in Area::around(eye, reach).cells(parts.cell) {
            let away = Area::of_cell(cell, parts.cell).distance(eye);
            let holds = self.far.cells.contains_key(&cell) || self.stream.sleeps_in(cell);
            if away <= reach && holds {
                near.insert(Part::Cell(cell), away);
            }
        }
        for (root, area) in &self.far.wide {
            let away = area.distance(eye);
            if away <= reach {
                near.insert(Part::Wide(*root), away);
            }
        }
        // One that is being made is thrown away later.
        self.far.stands.retain(|part, _| near.contains_key(part));
        let mut shown = BTreeSet::new();
        for part in self.far.stands.keys() {
            let missing = match part {
                Part::Cell(cell) => self.stream.misses_in(*cell, &self.level.map),
                Part::Wide(root) => self.stream.misses(*root, &self.level.map),
            };
            if missing {
                shown.insert(*part);
            }
        }
        for (part, stand) in &mut self.far.stands {
            stand.shown = stand.model.is_some() && shown.contains(part);
        }
        let known = &self.far.stands;
        let mut wanted: Vec<(Part, f32)> = near
            .into_iter()
            .filter(|(part, _)| !known.contains_key(part))
            .collect();
        wanted.sort_by(|a, b| b.1.total_cmp(&a.1));
        self.far.wanted = wanted.into_iter().map(|(part, _)| part).collect();
    }

    fn build(&mut self, part: Part, parts: Parts) {
        let (roots, corner, name): (BTreeSet<EntityId>, _, _) = match part {
            Part::Cell(cell) => {
                let level = self.far.cells.get(&cell).into_iter().flatten();
                let here = level.filter(|root| match self.stream.home_of(**root) {
                    Some(home) => home == Home::Cell(cell),
                    None => true,
                });
                let mut roots: BTreeSet<EntityId> = here.copied().collect();
                roots.extend(self.stream.asleep_in(cell));
                let low = Area::of_cell(cell, parts.cell).low;
                let name = format!("(far {} {})", cell[0], cell[1]);
                (roots, Vec3::new(low[0], 0.0, low[1]), name)
            }
            Part::Wide(root) => {
                let entity = self.level.document.entities.get(&root);
                let at = entity.map_or(Vec3::ZERO, |entity| entity.transform.translation);
                (BTreeSet::from([root]), at, format!("(far {root})"))
            }
        };
        let mut things: Vec<(String, Shared, Transform)> = Vec::new();
        for root in roots {
            if self.stream.is_gone(root, &self.level.map) {
                continue;
            }
            for (model, at) in self.seen_of(root) {
                let thin = self.far.thin.entry(model.clone()).or_default().clone();
                let mut at = at;
                at.translation -= corner;
                things.push((model, thin, at));
            }
        }
        let stand = Stand {
            name,
            corner,
            model: None,
            shown: false,
        };
        self.far.stands.insert(part, stand);
        if things.is_empty() {
            return;
        }
        let (files, document) = (self.files.clone(), self.level.document.clone());
        let laid = self.level.laid.clone();
        let smallest = parts.reach * TOO_SMALL;
        let task = self.crew.run(move || {
            let things = things.into_iter().map(|(name, thin, at)| {
                thin.get_or_init(|| {
                    let model = laid.model(&files, &document, &name);
                    model
                        .map(|model| thin_out(&model.document))
                        .unwrap_or_default()
                });
                (thin, at)
            });
            merge(things.collect(), smallest)
        });
        self.far.building = Some((part, task));
    }

    /// The models of a group and where they are.
    fn seen_of(&self, root: EntityId) -> Vec<(String, Transform)> {
        let Ok(group) = self.as_kept(root) else {
            return Vec::new();
        };
        let places = places(&group.iter().collect::<Vec<_>>());
        let mut hidden: BTreeSet<EntityId> = BTreeSet::new();
        loop {
            // What hangs on something hidden is so too.
            let below = |entity: &&ResolvedEntity| {
                let base = entity.parent.is_some_and(|parent| hidden.contains(&parent));
                (entity.components.hidden || base) && !hidden.contains(&entity.id)
            };
            let more: Vec<EntityId> = group.iter().filter(below).map(|entity| entity.id).collect();
            if more.is_empty() {
                break;
            }
            hidden.extend(more);
        }
        let shown = group.iter().filter(|entity| !hidden.contains(&entity.id));
        let seen = shown.filter_map(|entity| {
            let model = entity.components.model.as_ref()?;
            Some((model.asset.clone(), *places.get(&entity.id)?))
        });
        seen.collect()
    }
}

/// One model from several, the largest first.
fn merge(mut things: Vec<(Shared, Transform)>, smallest: f32) -> Option<Model> {
    let size = |(thin, at): &(Shared, Transform)| {
        let scale = at.scale.x.abs().max(at.scale.y.abs()).max(at.scale.z.abs());
        thin.get().map_or(0.0, |thin| thin.radius * scale)
    };
    things.retain(|thing| size(thing) >= smallest);
    things.sort_by(|a, b| size(b).total_cmp(&size(a)));
    let mut all = GlbPrimitive {
        positions: Vec::new(),
        normals: Vec::new(),
        texcoords: Vec::new(),
        texcoords_1: Vec::new(),
        colors: Vec::new(),
        tangents: Vec::new(),
        joints: Vec::new(),
        weights: Vec::new(),
        indices: Vec::new(),
        material: Some(0),
        morph_targets: Vec::new(),
    };
    for (thin, at) in &things {
        let Some(thin) = thin.get() else { continue };
        if (all.indices.len() + thin.indices.len()) / 3 > MOST {
            break;
        }
        let first = all.positions.len() as u32;
        for (point, normal) in thin.points.iter().zip(&thin.normals) {
            all.positions.push(at.transform_point(*point).to_array());
            let Vec3 { x, y, z } = *normal;
            let normal = Vec3::new(x / at.scale.x, y / at.scale.y, z / at.scale.z);
            let normal = at.rotation.rotate_vec(normal).normalize();
            all.normals.push(normal.to_array());
        }
        all.colors.extend(&thin.colors);
        // What is mirrored is seen from the other side.
        let mirrored = at.scale.x * at.scale.y * at.scale.z < 0.0;
        for corners in thin.indices.as_chunks::<3>().0 {
            let [a, b, c] = corners.map(|index| first + index);
            all.indices
                .extend(if mirrored { [a, c, b] } else { [a, b, c] });
        }
    }
    if all.indices.is_empty() {
        return None;
    }
    let still = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    Some(Model::to_look_at(GlbDocument {
        meshes: vec![GlbMesh {
            name: None,
            primitives: vec![all],
            morph_weights: Vec::new(),
        }],
        nodes: vec![GlbNode {
            name: None,
            parent: None,
            mesh: Some(0),
            skin: None,
            morph_weights: None,
            simpler: Vec::new(),
            place: GlbPlace {
                translation: [0.0; 3],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0; 3],
            },
            local_matrix: still,
            world_matrix: still,
        }],
        materials: vec![GlbMaterial {
            metallic_factor: 0.0,
            roughness_factor: 0.9,
            ..GlbMaterial::default()
        }],
        textures: Vec::new(),
        samplers: Vec::new(),
        images: Vec::new(),
        skins: Vec::new(),
        animations: Vec::new(),
        shown: vec![true],
        vrm: None,
    }))
}

/// Leaves only as much of a model as can be seen from far away.
fn thin_out(document: &GlbDocument) -> Thin {
    let mut out = Thin::default();
    let shown = document.nodes.iter().zip(&document.shown);
    let shown: Vec<_> = shown
        .filter(|(_, shown)| **shown)
        .filter_map(|(node, _)| Some((node, document.meshes.get(node.mesh?)?)))
        .collect();
    let all = shown.iter().flat_map(|(_, mesh)| &mesh.primitives);
    let all: usize = all.map(|part| part.indices.len() / 3).sum();
    for (node, mesh) in shown {
        // Where the joints put what hangs on a skeleton, in the pose of the file.
        let skin = node.skin.and_then(|skin| document.skins.get(skin));
        let joints: Vec<[[f64; 4]; 4]> = match skin {
            Some(skin) => {
                let joints = skin.joints.iter().zip(&skin.inverse_bind);
                let joints = joints.filter_map(|(joint, bind)| {
                    Some(product(&document.nodes.get(*joint)?.world_matrix, bind))
                });
                joints.collect()
            }
            None => vec![node.world_matrix],
        };
        let Some(first) = joints.first() else {
            continue;
        };
        let [x, y, z] = [0, 1, 2].map(|column| {
            let row = |row: usize| first[row][column] as f32;
            Vec3::new(row(0), row(1), row(2))
        });
        let mirrored = x.cross(y).dot(z) < 0.0;
        for part in &mesh.primitives {
            let place = |index: usize| {
                let [x, y, z] = part.positions[index].map(f64::from);
                let mut out = Vec3::ZERO;
                let mut add = |matrix: &[[f64; 4]; 4], weight: f32| {
                    let row = |row: usize| {
                        let [a, b, c, d] = matrix[row];
                        (a * x + b * y + c * z + d) as f32
                    };
                    out += Vec3::new(row(0), row(1), row(2)) * weight;
                };
                match (skin, part.joints.get(index), part.weights.get(index)) {
                    (Some(_), Some(on), Some(weights)) => {
                        for (joint, weight) in on.iter().zip(weights) {
                            if let Some(matrix) = joints.get(usize::from(*joint)) {
                                add(matrix, *weight);
                            }
                        }
                    }
                    _ => add(first, 1.0),
                }
                out
            };
            // Corners at one place are one, whatever their picture or normal. A place is as exact as
            // matters here, because the two sides of a seam are often a little apart.
            let placed: Vec<Vec3> = (0..part.positions.len()).map(place).collect();
            let far = placed.iter().flat_map(|point| point.to_array());
            let grain = far.fold(0.0, |far: f32, v| far.max(v.abs())) / 10_000.0;
            let mut known = BTreeMap::new();
            let mut points: Vec<[f32; 3]> = Vec::new();
            let mut same = Vec::with_capacity(part.positions.len());
            for point in placed {
                let point = point.to_array();
                let index = *known
                    .entry(point.map(|v| (v / grain).round() as i32))
                    .or_insert_with(|| {
                        points.push(point);
                        points.len() as u32 - 1
                    });
                same.push(index);
            }
            let corners = part.indices.as_chunks::<3>().0.iter();
            let faces: Vec<[u32; 3]> = corners
                .map(|corners| corners.map(|index| same[index as usize]))
                .filter(|[a, b, c]| a != b && b != c && c != a)
                .map(|[a, b, c]| if mirrored { [a, c, b] } else { [a, b, c] })
                .collect();
            let target = (LEFT * faces.len()).div_ceil(all.max(1)).max(4);
            let simple =
                adaptive_geom::optimize::simplify_qem(&points, &faces, target, 0.25, false);
            let ways = normals_of(&points, &faces);
            let color = color_of(document, part.material);
            out.add(&points, &ways, &simple.indices, color);
        }
    }
    let far = out.points.iter().map(|point| point.length());
    out.radius = far.fold(0.0, f32::max);
    out
}

impl Thin {
    fn add(&mut self, points: &[[f32; 3]], ways: &[Vec3], faces: &[[u32; 3]], color: [f32; 4]) {
        let mut used = BTreeMap::new();
        for index in faces.iter().flatten() {
            let now = *used.entry(*index).or_insert_with(|| {
                self.points.push(Vec3::from_array(points[*index as usize]));
                self.normals.push(ways[*index as usize]);
                self.colors.push(color);
                self.points.len() as u32 - 1
            });
            self.indices.push(now);
        }
    }
}

fn product(a: &[[f64; 4]; 4], b: &[[f64; 4]; 4]) -> [[f64; 4]; 4] {
    std::array::from_fn(|row| {
        std::array::from_fn(|column| (0..4).map(|k| a[row][k] * b[k][column]).sum())
    })
}

/// The way out at each point, from the faces around it. Larger ones count for more.
fn normals_of(points: &[[f32; 3]], faces: &[[u32; 3]]) -> Vec<Vec3> {
    let mut out = vec![Vec3::ZERO; points.len()];
    for corners in faces {
        let [a, b, c] = corners.map(|index| Vec3::from_array(points[index as usize]));
        let face = (b - a).cross(c - a);
        for index in corners {
            out[*index as usize] += face;
        }
    }
    let unit = |way: Vec3| {
        if way.length() > 0.0 {
            way.normalize()
        } else {
            Vec3::Y
        }
    };
    out.into_iter().map(unit).collect()
}

/// The colour of a material with its picture seen from far away.
fn color_of(document: &GlbDocument, material: Option<usize>) -> [f32; 4] {
    let Some(material) = material.and_then(|index| document.materials.get(index)) else {
        return [0.5, 0.5, 0.5, 1.0];
    };
    let [r, g, b, _] = material.base_color_factor;
    let picture = material.base_color_texture.as_ref();
    let image = picture.and_then(|picture| *document.textures.get(picture.index)?);
    let image = image.and_then(|image| document.images.get(image));
    let average = image
        .and_then(|image| average(&image.data.read().ok()?))
        .unwrap_or([1.0; 3]);
    [r * average[0], g * average[1], b * average[2], 1.0]
}

/// The average of a picture in linear light.
fn average(file: &[u8]) -> Option<[f32; 3]> {
    if picture_blocks::File::is_one(file) {
        let file = picture_blocks::File::open(file.to_vec()).ok()?;
        let (.., rgba) = file.pixels(64, picture_blocks::Kind::Color).ok()?;
        return average_of(&rgba, 4);
    }
    let limits = DecodeLimits::standard_4k();
    let image = if file.starts_with(b"\x89PNG") {
        decode_png(file, &limits).ok()?
    } else {
        decode_jpeg(file, &limits).ok()?
    };
    let channels = usize::from(image.channels);
    let values: Vec<u8> = match image.sample {
        SampleFormat::U8 => image.data,
        // The high byte of each number.
        SampleFormat::U16 => image.data.as_chunks::<2>().0.iter().map(|v| v[1]).collect(),
        _ => return None,
    };
    average_of(&values, channels)
}

fn average_of(values: &[u8], channels: usize) -> Option<[f32; 3]> {
    let pixels = values.chunks_exact(channels.max(1));
    // A few thousand are enough. The step fits no usual width, so that they are spread.
    let step = (pixels.len() / 4_096).max(1) | 1;
    let (mut sum, mut weight) = ([0.0; 3], 0.0);
    for pixel in pixels.step_by(step) {
        let light = |value: u8| (f32::from(value) / 255.0).powf(2.2);
        let (color, alpha) = match *pixel {
            [v] => ([v; 3], 255),
            [v, a] => ([v; 3], a),
            [r, g, b] => ([r, g, b], 255),
            [r, g, b, a, ..] => ([r, g, b], a),
            [] => return None,
        };
        let alpha = f32::from(alpha) / 255.0;
        for (sum, value) in sum.iter_mut().zip(color) {
            *sum += light(value) * alpha;
        }
        weight += alpha;
    }
    (weight > 0.0).then(|| sum.map(|sum| sum / weight))
}

#[cfg(test)]
mod tests {
    use foundation::quat::Quat;

    use super::*;

    #[test]
    fn a_ball_keeps_its_shape_and_color() {
        // A ball of glass-green pixels, half a metre above its origin.
        let ball = gpu::scene::Mesh::sphere(1.0, 40);
        let pixels = [0, 200, 0, 255].repeat(16 * 16);
        let picture = mediaio::png::export_rgba_png_bytes(16, 16, &pixels).unwrap();
        let at = |v: &gpu::scene::Vertex| [v.position[0], v.position[1] + 0.5, v.position[2]];
        let part = GlbPrimitive {
            positions: ball.vertices.iter().map(at).collect(),
            normals: ball.vertices.iter().map(|v| v.normal).collect(),
            texcoords: ball.vertices.iter().map(|v| v.uv).collect(),
            texcoords_1: Vec::new(),
            colors: Vec::new(),
            tangents: Vec::new(),
            joints: Vec::new(),
            weights: Vec::new(),
            indices: ball.indices.clone(),
            material: Some(0),
            morph_targets: Vec::new(),
        };
        let one = merge(vec![(Shared::default(), Transform::IDENTITY)], 0.1);
        assert!(one.is_none(), "there is nothing to be seen");
        let mut document = one_part(part);
        document.materials = vec![GlbMaterial {
            base_color_texture: Some(scene::gltf::GlbTextureInfo {
                index: 0,
                tex_coord: 0,
                transform: scene::gltf::GlbTextureTransform::default(),
            }),
            ..GlbMaterial::default()
        }];
        document.textures = vec![Some(0)];
        document.images = vec![scene::gltf::GlbImage {
            name: None,
            mime_type: None,
            uri: None,
            data: picture.into(),
        }];
        let thin = thin_out(&document);
        let count = thin.indices.len() / 3;
        assert!(
            ball.indices.len() / 3 > 1_000 && (40..=200).contains(&count),
            "{count}"
        );
        for (point, normal) in thin.points.iter().zip(&thin.normals) {
            let out = *point - Vec3::new(0.0, 0.5, 0.0);
            assert!((out.length() - 1.0).abs() < 1e-3);
            assert!(out.dot(*normal) > 0.9, "{point:?} {normal:?}");
        }
        assert!((thin.radius - 1.5).abs() < 0.05, "{}", thin.radius);
        let [r, g, b, _] = thin.colors[0];
        assert!(r < 0.01 && (g - 0.586).abs() < 0.01 && b < 0.01, "{g}");

        let shared = Shared::default();
        shared.get_or_init(|| thin);
        let mut large = Transform::new(Vec3::new(5.0, 0.0, 0.0), Quat::IDENTITY, Vec3::ONE);
        large.scale = Vec3::new(-4.0, 4.0, 4.0);
        let small = Transform::IDENTITY;
        let both = merge(vec![(shared.clone(), small), (shared, large)], 3.0).unwrap();
        let points = &both.document.meshes[0].primitives[0].positions;
        assert_eq!(
            both.document.meshes[0].primitives[0].indices.len() / 3,
            count
        );
        assert!(points.iter().all(|[x, ..]| (0.9..9.1).contains(x)));
        let normals = &both.document.meshes[0].primitives[0].normals;
        for (point, normal) in points.iter().zip(normals) {
            let out = Vec3::from_array(*point) - Vec3::new(5.0, 2.0, 0.0);
            assert!(out.normalize().dot(Vec3::from_array(*normal)) > 0.9);
        }
        for corners in both.document.meshes[0].primitives[0]
            .indices
            .as_chunks::<3>()
            .0
        {
            let [a, b, c] = corners.map(|index| Vec3::from_array(points[index as usize]));
            let way = (b - a).cross(c - a);
            assert!(way.dot(a - Vec3::new(5.0, 2.0, 0.0)) > 0.0);
        }
        assert!(gpu::scene::Model::from_document(&both.document).is_ok());
    }

    #[test]
    fn a_figure_stands_as_in_its_file() {
        let example = "../../../platform/game-script/examples/key_and_door/models/player.glb";
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(example);
        let model = Model::new(std::fs::read(path).unwrap(), |uri| Err(uri.into())).unwrap();
        assert!(!model.document.skins.is_empty());
        let ends = |points: &[Vec3]| {
            let low = points.iter().copied().reduce(Vec3::min).unwrap();
            (low, points.iter().copied().reduce(Vec3::max).unwrap())
        };
        let (low, high) = ends(&model.solid.triangles().vertices);
        let (far_low, far_high) = ends(&thin_out(&model.document).points);
        assert!((low - far_low).length() < 0.2, "{low:?} {far_low:?}");
        assert!((high - far_high).length() < 0.2, "{high:?} {far_high:?}");
    }

    fn one_part(part: GlbPrimitive) -> GlbDocument {
        let shape = Shared::default();
        shape.get_or_init(|| Thin {
            points: vec![Vec3::ZERO, Vec3::X, Vec3::Y],
            normals: vec![Vec3::Z; 3],
            colors: vec![[1.0; 4]; 3],
            indices: vec![0, 1, 2],
            radius: 1.0,
        });
        let model = merge(vec![(shape, Transform::IDENTITY)], 0.0).unwrap();
        let mut document = Arc::unwrap_or_clone(model.document);
        document.meshes[0].primitives = vec![part];
        document
    }
}
