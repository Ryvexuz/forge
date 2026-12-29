//! Reads glTF models into what the GPU takes. All of the slow work happens here, away from the
//! renderer, so a model can be prepared on another thread.
use super::decoded::{PictureFile, opened};
use super::{Rows, Vec3, cross, dot, sub, unit};
use mediaio::image::{Image as Read, SampleFormat};
use mediaio::jpeg::{decode_jpeg, jpeg_size};
use mediaio::limits::DecodeLimits;
use mediaio::png::{decode_png, png_size};
use picture_blocks::{File, Kind};
use scene::gltf::{
    GlbAlphaMode, GlbDocument, GlbMaterial, GlbPrimitive, GlbSampler, GlbTextureInfo,
};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

/// Largest pictures a model may bring.
const LIMITS: DecodeLimits = DecodeLimits {
    max_width: 16384,
    max_height: 16384,
    max_pixels: 1 << 28,
    max_bytes: 1 << 30,
    ..DecodeLimits::standard_4k()
};

/// A model that is ready to be uploaded with [`super::SceneRenderer::add_model`].
///
/// Everything of a glTF 2.0 file is kept that bears on how it looks: all core maps, both sets of
/// texture coordinates, vertex colours, skins, morph targets and the `KHR` material extensions
/// that [`GlbMaterial`] lists. Cameras, lights and animations are left to the caller.
#[derive(Clone, Debug)]
pub struct Model {
    pub(super) positions: Vec<Vec3>,
    /// Normal and tangent.
    pub(super) frames: Vec<[u32; 2]>,
    pub(super) looks: Vec<PackedLook>,
    pub(super) indices: Vec<u32>,
    /// Joints and weights, or empty when nothing bends.
    pub(super) skin: Vec<[u16; 8]>,
    /// Nine numbers for each vertex of each morph target: position, normal, tangent.
    pub(super) deltas: Vec<f32>,
    pub(super) parts: Vec<Part>,
    pub(super) materials: Vec<GlbMaterial>,
    pub(super) samplers: Vec<GlbSampler>,
    /// For each texture, its picture in `images`.
    pub(super) textures: Vec<Option<usize>>,
    pub(super) images: Vec<Option<Image>>,
    /// Where the file itself puts each joint.
    pub(super) rest: Vec<Rows>,
    pub(super) weights: usize,
    /// Its parts are pictures of something that is not flat.
    pub(super) flat: bool,
}

/// Two sets of texture coordinates and a colour.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct PackedLook {
    pub uv: [f32; 4],
    pub color: u32,
}

/// A decoded picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// Four bytes for each pixel, top row first.
    pub rgba: Vec<u8>,
}

/// A picture of a model.
#[derive(Clone, Debug)]
pub(super) enum Image {
    Pixels(Arc<PictureFile>),
    /// Stays as it is in its file until the loader brings it to the graphics card, for its pixels
    /// can take ten times as much memory.
    File(Arc<Ktx2>),
}

#[derive(Debug)]
pub(super) struct Ktx2 {
    pub file: File,
    /// The same with [`FEW`] pixels on its longest side at most.
    pub small: OnceLock<Arc<Picture>>,
}

/// Enough to know the colours in a picture by.
pub(super) const FEW: u32 = 256;

impl Image {
    /// Its width and height.
    pub fn size(&self) -> (u32, u32) {
        match self {
            Self::Pixels(picture) => picture.size(),
            Self::File(image) => image.file.size(),
        }
    }

    /// Its colours. Those of a KTX2 file are smaller than it, as are those of one that is on the
    /// graphics card already. What cannot be read is grey here, and the loader says what is wrong
    /// with it.
    pub fn colors(&self) -> &Picture {
        static GREY: OnceLock<Picture> = OnceLock::new();
        let grey = || Picture::new((1, 1, vec![128, 128, 128, 255]));
        match self {
            Self::Pixels(picture) => picture
                .few(Kind::Color)
                .unwrap_or_else(|_| GREY.get_or_init(grey)),
            Self::File(image) => image.colors(),
        }
    }
}

impl Image {
    /// How much of it has less than `most` in one of its channels, as far as can be told from a few of its pixels.
    /// Nothing if it cannot be read.
    pub fn share_below(&self, channel: usize, most: f32) -> f32 {
        let small;
        let picture = match self {
            Self::Pixels(picture) => picture.few(Kind::Numbers).ok(),
            Self::File(image) => {
                small = image.file.pixels(64, Kind::Numbers).ok().map(Picture::new);
                small.as_ref()
            }
        };
        let Some(picture) = picture else { return 0.0 };
        let texels = picture.rgba.as_chunks::<4>().0;
        let step = (texels.len() / 4096).max(1) | 1;
        let some = texels.iter().step_by(step);
        let count = some.len().max(1);
        let below = some.filter(|texel| f32::from(texel[channel]) < most * 255.0);
        below.count() as f32 / count as f32
    }
}

impl From<Picture> for Image {
    fn from(picture: Picture) -> Self {
        Self::Pixels(Arc::new(picture.into()))
    }
}

impl Ktx2 {
    pub fn colors(&self) -> &Arc<Picture> {
        self.small.get_or_init(|| {
            let read = self.file.pixels(FEW, Kind::Color);
            let grey = |_| (1, 1, vec![128, 128, 128, 255]);
            Arc::new(Picture::new(read.unwrap_or_else(grey)))
        })
    }
}

impl Picture {
    pub(super) fn new((width, height, rgba): (u32, u32, Vec<u8>)) -> Self {
        Self {
            width,
            height,
            rgba,
        }
    }

    /// The same, or a smaller one if a side is longer than this.
    pub(super) fn within(&self, most: u32, kind: Kind) -> Cow<'_, Self> {
        let size = (self.width, self.height);
        let less = picture_blocks::smaller(size, &self.rgba, most, kind);
        less.map_or(Cow::Borrowed(self), |less| Cow::Owned(Self::new(less)))
    }

    /// Reads a PNG, JPEG or KTX2 file.
    pub fn from_file(bytes: &[u8]) -> Result<Self, String> {
        decode_picture(bytes).map_err(|e| format!("the picture {e}"))
    }

    pub(super) fn check(&self, limit: u32) -> Result<(), String> {
        let (width, height) = (self.width, self.height);
        if width.min(height) == 0 || width.max(height) > limit {
            return Err(format!("a picture of {width} by {height} pixels"));
        }
        if self.rgba.len() != width as usize * height as usize * 4 {
            let count = self.rgba.len();
            return Err(format!("{count} bytes for {width} by {height} pixels"));
        }
        Ok(())
    }
}

/// Triangles with one material at one place in the model.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Part {
    pub geometry: Geometry,
    pub material: usize,
    /// From the part to the model. The skeleton alone places what hangs on it.
    pub transform: Rows,
    pub skinned: bool,
    pub weights: Vec<f32>,
    /// Where its weights start among those of the whole model.
    pub first_weight: usize,
}

/// Triangles that several parts may share.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Geometry {
    pub first_index: u32,
    pub indices: u32,
    pub first_vertex: u32,
    pub vertices: u32,
    pub targets: u32,
    /// Where its morph targets start in `Model::deltas`.
    pub deltas: u32,
    pub center: Vec3,
    pub radius: f32,
    pub half: Vec3,
    /// How far each morph target moves any vertex.
    pub reach: Vec<f32>,
    /// Joints with the sphere of vertices that hang on each.
    pub joints: Vec<(u32, Vec3, f32)>,
    /// For a joint and another, both of which hold corners of the same triangles: the sphere of those corners that
    /// hang on the other one. In order.
    pub seams: Vec<([u32; 2], Vec3, f32)>,
    pub tangents: bool,
    /// Each triangle shows from both sides as if the eye were before it: the file had one for either side.
    pub twins: bool,
    /// There is no second set of texture coordinates, but where flat sides end, see edges.rs.
    pub ends: bool,
}

pub(super) const IDENTITY: Rows = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
];

/// The matrix that does what `first` does and then what `then` does.
pub(super) fn after(then: &Rows, first: &Rows) -> Rows {
    std::array::from_fn(|r| {
        std::array::from_fn(|c| {
            let turned: f32 = (0..3).map(|k| then[r][k] * first[k][c]).sum();
            turned + if c == 3 { then[r][3] } else { 0.0 }
        })
    })
}

pub(super) fn moved(rows: &Rows, p: Vec3) -> Vec3 {
    rows.map(|[x, y, z, w]| x * p[0] + y * p[1] + z * p[2] + w)
}

/// The most that a matrix lengthens anything.
pub(super) fn stretch(rows: &Rows) -> f32 {
    let column = |k: usize| [rows[0][k], rows[1][k], rows[2][k]];
    let [x, y, z] = [column(0), column(1), column(2)];
    let square = [x, y, z].map(|c| dot(c, c));
    let longest = square.into_iter().fold(0.0, f32::max);
    let skew = dot(x, y).abs() + dot(y, z).abs() + dot(z, x).abs();
    // Without shear the longest axis bounds the stretch. Otherwise their sum does.
    if skew < 1e-3 * longest {
        longest.sqrt()
    } else {
        square.iter().sum::<f32>().sqrt()
    }
}

/// Whether a matrix turns things inside out.
pub(super) fn mirrors(rows: &Rows) -> bool {
    let [x, y, z] = rows.map(|[a, b, c, _]| [a, b, c]);
    dot(x, cross(y, z)) < 0.0
}

fn narrow(rows: &[[f64; 4]; 4]) -> Rows {
    std::array::from_fn(|r| rows[r].map(|v| v as f32))
}

/// Eight faces of an octahedron, unfolded into a square. packed.wgsl undoes it.
pub(super) fn pack_direction(v: Vec3) -> u32 {
    let n = unit(v, [0.0, 1.0, 0.0]);
    let len = n[0].abs() + n[1].abs() + n[2].abs();
    let (mut x, mut z) = (n[0] / len, n[2] / len);
    if n[1] < 0.0 {
        (x, z) = ((1.0 - z.abs()).copysign(x), (1.0 - x.abs()).copysign(z));
    }
    let snorm = |v: f32| u32::from((v.clamp(-1.0, 1.0) * 32767.0).round() as i16 as u16);
    snorm(x) | snorm(z) << 16
}

/// What [`pack_direction`] has packed.
pub(super) fn unpack_direction(packed: u32) -> Vec3 {
    let snorm = |half: u32| (f32::from(half as u16 as i16) / 32767.0).max(-1.0);
    let (x, z) = (snorm(packed & 0xffff), snorm(packed >> 16));
    let y = 1.0 - x.abs() - z.abs();
    if y < 0.0 {
        let (a, b) = (1.0 - z.abs(), 1.0 - x.abs());
        return unit([a.copysign(x), y, b.copysign(z)], [0.0, 1.0, 0.0]);
    }
    unit([x, y, z], [0.0, 1.0, 0.0])
}

pub(super) fn pack_tangent([x, y, z, w]: [f32; 4]) -> u32 {
    pack_direction([x, y, z]) & !1 | u32::from(w < 0.0)
}

/// Sphere around the middle of the bounding box.
pub(super) fn sphere(points: impl Iterator<Item = Vec3> + Clone) -> (Vec3, f32) {
    let (mut lo, mut hi) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
    for p in points.clone() {
        lo = std::array::from_fn(|k| lo[k].min(p[k]));
        hi = std::array::from_fn(|k| hi[k].max(p[k]));
    }
    if lo[0] > hi[0] {
        return ([0.0; 3], 0.0);
    }
    let center: Vec3 = std::array::from_fn(|k| 0.5 * (lo[k] + hi[k]));
    let far = points
        .map(|p| dot(sub(p, center), sub(p, center)))
        .fold(0.0, f32::max);
    (center, far.sqrt())
}

/// See [`Geometry::seams`]. The joints and weights are those of the corners.
fn seams(primitive: &GlbPrimitive, skin: &[[u16; 8]]) -> Vec<([u32; 2], Vec3, f32)> {
    let held = |v: usize| {
        let of = skin[v];
        (0..4).filter(move |k| of[4 + k] > 0).map(move |k| of[k])
    };
    // The joints of all triangles at each corner.
    let mut near: Vec<Vec<u16>> = vec![Vec::new(); skin.len()];
    let corners = if skin.is_empty() {
        &[][..]
    } else {
        &primitive.indices
    };
    for triangle in corners.as_chunks::<3>().0 {
        for &v in triangle {
            for joint in triangle.iter().flat_map(|&other| held(other as usize)) {
                if !near[v as usize].contains(&joint) {
                    near[v as usize].push(joint);
                }
            }
        }
    }
    let mut between: BTreeMap<[u32; 2], Vec<Vec3>> = BTreeMap::new();
    for (v, near) in near.iter().enumerate() {
        for (&one, other) in near
            .iter()
            .flat_map(|one| held(v).map(move |other| (one, other)))
        {
            if one != other {
                let points = between.entry([one, other].map(u32::from)).or_default();
                points.push(primitive.positions[v]);
            }
        }
    }
    let spheres = between.into_iter().map(|(joints, points)| {
        let (center, radius) = sphere(points.into_iter());
        (joints, center, radius)
    });
    spheres.collect()
}

/// The smallest sphere around two.
pub(super) fn around_both((a, r): (Vec3, f32), (b, s): (Vec3, f32)) -> (Vec3, f32) {
    let gap = sub(b, a);
    let far = dot(gap, gap).sqrt();
    if far + s <= r {
        return (a, r);
    }
    if far + r <= s {
        return (b, s);
    }
    let radius = 0.5 * (far + r + s);
    let share = (radius - r) / far;
    (std::array::from_fn(|k| a[k] + share * gap[k]), radius)
}

/// How far points reach from the middle of the box around them, along each axis.
pub(super) fn half_box(points: impl Iterator<Item = Vec3>, center: Vec3) -> Vec3 {
    points.fold([0.0; 3], |far, p| {
        std::array::from_fn(|k| far[k].max((p[k] - center[k]).abs()))
    })
}

/// The same for the box around that box after a transform.
pub(super) fn turned_box(rows: &Rows, half: Vec3) -> Vec3 {
    rows.map(|r| (0..3).map(|k| r[k].abs() * half[k]).sum())
}

impl Model {
    /// Reads a binary or text glTF. `read` returns the files it keeps beside itself, by the path
    /// written in it.
    pub fn from_gltf(
        bytes: &[u8],
        read: impl FnMut(&str) -> Result<Vec<u8>, String>,
    ) -> Result<Self, String> {
        let document = scene::gltf::import_gltf_file(bytes, read).map_err(|e| e.to_string())?;
        Self::from_document(&document)
    }

    /// Takes the nodes that [`GlbDocument::shown`] marks.
    pub fn from_document(document: &GlbDocument) -> Result<Self, String> {
        Self::from_nodes(document, &document.shown)
    }

    /// The simpler versions of a model that come along in its file (`MSFT_lod`), from the finest to the simplest.
    pub fn simpler_from_document(document: &GlbDocument) -> Result<Vec<Self>, String> {
        let versions = document.simpler();
        let versions = versions.iter();
        versions
            .map(|shown| Self::from_nodes(document, shown))
            .collect()
    }

    fn from_nodes(document: &GlbDocument, shown: &[bool]) -> Result<Self, String> {
        let mut model = Self {
            positions: Vec::new(),
            frames: Vec::new(),
            looks: Vec::new(),
            indices: Vec::new(),
            skin: Vec::new(),
            deltas: Vec::new(),
            parts: Vec::new(),
            materials: document.materials.clone(),
            samplers: document.samplers.clone(),
            textures: document.textures.clone(),
            images: Vec::new(),
            rest: Vec::new(),
            weights: document.morph_slots().count(),
            flat: false,
        };
        // For primitives without a material.
        model.materials.push(GlbMaterial::default());

        let mut first_joint = Vec::new();
        for skin in &document.skins {
            first_joint.push(model.rest.len());
            for (&joint, bind) in skin.joints.iter().zip(&skin.inverse_bind) {
                let place = narrow(&document.nodes[joint].world_matrix);
                model.rest.push(after(&place, &narrow(bind)));
            }
        }

        let mut first_weight = vec![0; document.nodes.len()];
        for (at, (node, target, _)) in document.morph_slots().enumerate() {
            if target == 0 {
                first_weight[node] = at;
            }
        }
        // Of those with holes many have a triangle for either side.
        let leafy = |material: usize| {
            let m = &document.materials[material];
            m.alpha_mode == GlbAlphaMode::Mask && !m.double_sided
        };
        let mut known = BTreeMap::new();
        let nodes = document.nodes.iter().zip(shown);
        for (at_node, (node, _)) in nodes.enumerate().filter(|(_, (_, shown))| **shown) {
            let Some(index) = node.mesh else { continue };
            let mesh = &document.meshes[index];
            for (at, primitive) in mesh.primitives.iter().enumerate() {
                if primitive.indices.is_empty() {
                    continue;
                }
                let place = || format!("mesh {index}, primitive {at}");
                let skinned = node.skin.is_some() && !primitive.joints.is_empty();
                let skin = node.skin.filter(|_| skinned);
                // Morph weights differ from node to node, so what they change is not shared.
                let own = (!primitive.morph_targets.is_empty()).then_some(at_node);
                let geometry = match known.get(&(index, at, skin, own)) {
                    Some(geometry) => Geometry::clone(geometry),
                    None => {
                        let joints = skin.map(|s| (first_joint[s], document.skins[s].joints.len()));
                        let added = model
                            .add_geometry(primitive, joints, primitive.material.is_some_and(leafy))
                            .map_err(|e| format!("{}: {e}", place()))?;
                        known.insert((index, at, skin, own), added.clone());
                        added
                    }
                };
                let weights = node.morph_weights.as_ref().unwrap_or(&mesh.morph_weights);
                let mut weights = weights.clone();
                weights.resize(geometry.targets as usize, 0.0);
                model.parts.push(Part {
                    material: primitive.material.unwrap_or(document.materials.len()),
                    transform: if skinned {
                        IDENTITY
                    } else {
                        narrow(&node.world_matrix)
                    },
                    skinned,
                    weights,
                    first_weight: first_weight[at_node],
                    geometry,
                });
            }
        }
        model.images = model.decode(document)?;
        Ok(model)
    }

    /// Centre and radius of a sphere that holds the model as the file poses it.
    #[must_use]
    pub fn bounds(&self) -> (Vec3, f32) {
        let corners = self.parts.iter().flat_map(|part| {
            part.spheres(&self.rest).into_iter().flat_map(|(c, r)| {
                [-r, r].into_iter().flat_map(move |d| {
                    (0..3).map(move |k| {
                        let mut p = c;
                        p[k] += d;
                        p
                    })
                })
            })
        });
        sphere(corners.collect::<Vec<_>>().into_iter())
    }

    /// How many joints [`super::Placed::joints`] has to have. The skins of the file follow each
    /// other, each in its own order.
    #[must_use]
    pub const fn joints(&self) -> usize {
        self.rest.len()
    }

    /// How many weights [`super::Placed::weights`] may have, see
    /// [`GlbDocument::morph_slots`].
    #[must_use]
    pub const fn weights(&self) -> usize {
        self.weights
    }

    pub(super) fn largest_picture(&self) -> u32 {
        let sizes = self.images.iter().flatten().map(Image::size);
        sizes.map(|(w, h)| w.max(h)).max().unwrap_or(0)
    }

    pub(super) fn largest_buffer(&self) -> u64 {
        let bytes = [
            size_of_val(&self.positions[..]),
            size_of_val(&self.looks[..]),
            size_of_val(&self.indices[..]),
            size_of_val(&self.deltas[..]),
        ];
        bytes.into_iter().max().unwrap_or(0) as u64
    }

    fn add_geometry(
        &mut self,
        primitive: &GlbPrimitive,
        joints: Option<(usize, usize)>,
        leafy: bool,
    ) -> Result<Geometry, String> {
        let flat;
        let primitive = if primitive.normals.is_empty() {
            flat = faceted(primitive);
            &flat
        } else {
            primitive
        };
        let count = primitive.positions.len();
        let whole = |name: &str, len: usize| match len {
            0 => Ok(false),
            _ if len == count => Ok(true),
            _ => Err(format!("{len} {name} for {count} positions")),
        };
        whole("normals", primitive.normals.len())?;
        let tangents = whole("tangents", primitive.tangents.len())?;
        whole("texture coordinates", primitive.texcoords.len())?;
        whole("second texture coordinates", primitive.texcoords_1.len())?;
        whole("colours", primitive.colors.len())?;

        // What bends has no edges that stay where they are.
        let stiff = joints.is_none() && primitive.morph_targets.is_empty();
        let ends = (stiff && primitive.texcoords_1.is_empty())
            .then(|| super::edges::sides(primitive))
            .flatten();
        let second = ends.as_ref().unwrap_or(&primitive.texcoords_1);

        let first_vertex = self.positions.len() as u32;
        self.positions.extend(&primitive.positions);
        for i in 0..count {
            let tangent = primitive.tangents.get(i).copied();
            self.frames.push([
                pack_direction(primitive.normals[i]),
                pack_tangent(tangent.unwrap_or([1.0, 0.0, 0.0, 1.0])),
            ]);
            let [a, b] =
                [&primitive.texcoords, second].map(|set| set.get(i).copied().unwrap_or_default());
            let [r, g, b2, alpha] = primitive.colors.get(i).copied().unwrap_or([1.0; 4]);
            self.looks.push(PackedLook {
                uv: [a[0], a[1], b[0], b[1]],
                color: super::renderer::tint([r, g, b2], alpha),
            });
        }
        let first_index = self.indices.len() as u32;
        // Counted from the start of the model, so that one draw can take in several parts.
        let once = leafy.then(|| one_side(&primitive.indices)).flatten();
        let twins = once.is_some();
        let indices = once.as_ref().unwrap_or(&primitive.indices);
        let drawn = indices.len() as u32;
        self.indices
            .extend(indices.iter().map(|i| i + first_vertex));

        let mut around: BTreeMap<u32, Vec<Vec3>> = BTreeMap::new();
        if let Some((first, held)) = joints {
            if primitive.joints.len() != count || primitive.weights.len() != count {
                return Err(format!(
                    "joints or weights for {count} positions are missing"
                ));
            }
            self.skin.resize(first_vertex as usize, [0; 8]);
            for i in 0..count {
                let (bound, mut weights) = (primitive.joints[i], primitive.weights[i]);
                let total: f32 = weights.iter().sum();
                if total <= 0.0 {
                    weights = [1.0, 0.0, 0.0, 0.0];
                } else {
                    weights = weights.map(|w| w / total);
                }
                let mut packed = [0; 8];
                for (k, (&joint, weight)) in bound.iter().zip(weights).enumerate() {
                    if weight <= 0.0 {
                        continue;
                    }
                    if usize::from(joint) >= held {
                        return Err(format!("joint {joint} of {held}"));
                    }
                    let joint = first + usize::from(joint);
                    packed[k] =
                        u16::try_from(joint).map_err(|_| "more than 65536 joints".to_owned())?;
                    packed[4 + k] = (weight * 65535.0).round() as u16;
                    around
                        .entry(joint as u32)
                        .or_default()
                        .push(primitive.positions[i]);
                }
                self.skin.push(packed);
            }
        }

        let skin = self.skin.get(first_vertex as usize..).unwrap_or_default();
        let seams = seams(primitive, skin);

        let deltas = self.deltas.len() as u32;
        let mut reach = Vec::new();
        for target in &primitive.morph_targets {
            let at = |set: &[Vec3], i: usize| set.get(i).copied().unwrap_or_default();
            for i in 0..count {
                self.deltas.extend(at(&target.positions, i));
                self.deltas.extend(at(&target.normals, i));
                self.deltas.extend(at(&target.tangents, i));
            }
            let far = target.positions.iter().map(|d| dot(*d, *d));
            reach.push(far.fold(0.0, f32::max).sqrt());
        }
        let used = primitive.indices.iter();
        let used = used.map(|&i| primitive.positions[i as usize]);
        let (center, radius) = sphere(used.clone());
        Ok(Geometry {
            first_index,
            indices: drawn,
            first_vertex,
            vertices: count as u32,
            targets: primitive.morph_targets.len() as u32,
            deltas,
            center,
            radius,
            half: half_box(used, center),
            reach,
            joints: around
                .into_iter()
                .map(|(joint, points)| {
                    let (center, radius) = sphere(points.into_iter());
                    (joint, center, radius)
                })
                .collect(),
            seams,
            tangents,
            twins,
            ends: primitive.texcoords_1.is_empty(),
        })
    }

    /// How high something of this material is above the lowest point of the model, as what its place in its
    /// own part is multiplied with, and 1 if it knows where its flat sides end. In parts that are turned
    /// differently there is no such answer, and it is only zeros.
    pub(super) fn stands(&self, material: usize) -> ([f32; 4], f32) {
        let own = || self.parts.iter().filter(|part| part.material == material);
        let ends = own().all(|part| part.geometry.ends);
        let ends = f32::from(ends && own().next().is_some());
        let up = |part: &Part| part.transform[1];
        let Some(first) = own().next().map(up) else {
            return ([0.0; 4], ends);
        };
        let alike = own().all(|part| {
            let mut pairs = up(part).into_iter().zip(first);
            !part.skinned && pairs.all(|(a, b)| (a - b).abs() < 1e-4)
        });
        if !alike {
            return ([0.0; 4], ends);
        }
        let lows = self.parts.iter().map(|part| {
            let [x, y, z, w] = up(part);
            let from = part.geometry.first_vertex as usize;
            let points = &self.positions[from..from + part.geometry.vertices as usize];
            let high = points.iter().map(|p| dot([x, y, z], *p) + w);
            high.fold(f32::MAX, f32::min)
        });
        let low = lows.fold(f32::MAX, f32::min);
        let [x, y, z, w] = first;
        ([x, y, z, w - low], ends)
    }

    /// Opens the pictures that a material uses.
    fn decode(&self, document: &GlbDocument) -> Result<Vec<Option<Image>>, String> {
        profiler::zone!("open pictures");
        let mut wanted = vec![false; document.images.len()];
        for part in &self.parts {
            let maps = maps_of(&self.materials[part.material]);
            for image in maps.iter().flatten().filter_map(|m| self.textures[m.index]) {
                wanted[image] = true;
            }
        }
        let jobs: Vec<usize> = (0..wanted.len()).filter(|&i| wanted[i]).collect();
        let pictures = threads::each(jobs.len(), |at| {
            let image = &document.images[jobs[at]];
            opened(&image.data).map_err(|e| {
                let name = image.name.as_deref().or(image.uri.as_deref()).unwrap_or("");
                format!("image {} {name}: {e}", jobs[at])
            })
        });
        let mut out: Vec<Option<Image>> = vec![None; wanted.len()];
        for (i, picture) in jobs.into_iter().zip(pictures) {
            out[i] = Some(picture?);
        }
        Ok(out)
    }
}

impl Part {
    /// Spheres that together hold the part in the space of the model, at the weights it is
    /// drawn with.
    pub(super) fn spheres(&self, joints: &[Rows]) -> Vec<(Vec3, f32)> {
        self.spheres_at(joints, &self.weights).collect()
    }

    pub(super) fn spheres_at(
        &self,
        joints: &[Rows],
        weights: &[f32],
    ) -> impl Iterator<Item = (Vec3, f32)> {
        let shape = &self.geometry;
        let grown = shape.reach.iter().zip(weights).map(|(r, w)| r * w.abs());
        let grown: f32 = grown.sum();
        let count = if self.skinned { shape.joints.len() } else { 1 };
        (0..count).map(move |i| {
            let (rows, center, radius) = if self.skinned {
                let (joint, center, radius) = shape.joints[i];
                (&joints[joint as usize], center, radius)
            } else {
                (&self.transform, shape.center, shape.radius)
            };
            (moved(rows, center), (radius + grown) * stretch(rows))
        })
    }
}

/// The textures of a material in the order the shader binds them.
pub(super) fn maps_of(m: &GlbMaterial) -> [Option<GlbTextureInfo>; 19] {
    let (specular, coat, sheen) = (&m.specular, &m.clearcoat, &m.sheen);
    let (film, leaf) = (&m.iridescence, &m.diffuse_transmission);
    [
        m.base_color_texture,
        m.metallic_roughness_texture,
        m.normal_texture,
        m.occlusion_texture,
        m.emissive_texture,
        specular.and_then(|s| s.texture),
        specular.and_then(|s| s.color_texture),
        coat.and_then(|c| c.texture),
        coat.and_then(|c| c.roughness_texture),
        coat.and_then(|c| c.normal_texture),
        sheen.and_then(|s| s.color_texture),
        sheen.and_then(|s| s.roughness_texture),
        m.transmission.and_then(|t| t.texture),
        m.volume.and_then(|v| v.texture),
        m.anisotropy.and_then(|a| a.texture),
        film.and_then(|f| f.texture),
        film.and_then(|f| f.thickness_texture),
        leaf.and_then(|l| l.texture),
        leaf.and_then(|l| l.color_texture),
    ]
}

/// What each of [`maps_of`] holds. Shaders read only the red channel of those that are single.
pub(super) const KINDS: [Kind; 19] = {
    use Kind::{Color, Numbers, Relief, Single};
    [
        Color, Numbers, Relief, Single, Color, // the core of glTF
        Numbers, Color, // specular
        Single, Numbers, Relief, // coat
        Color, Numbers, // sheen
        Single, Numbers, Numbers, // through, thickness, grain
        Single, Numbers, // film
        Numbers, Color, // leaf
    ]
};

/// A copy in which every triangle has corners and a normal of its own, as glTF asks for when a
/// file has no normals.
/// One of each two triangles that have the same corners and look opposite ways, if all have such a twin.
fn one_side(indices: &[u32]) -> Option<Vec<u32>> {
    let all = indices.as_chunks::<3>().0;
    // The same one the other way round begins with the same corner then.
    let named = |[a, b, c]: [u32; 3]| match a.min(b).min(c) {
        least if least == a => [a, b, c],
        least if least == b => [b, c, a],
        _ => [c, a, b],
    };
    let mut pairs: Vec<([u32; 3], bool, usize)> = Vec::with_capacity(all.len());
    for (at, corners) in all.iter().enumerate() {
        let [a, b, c] = named(*corners);
        pairs.push(([a, b.min(c), b.max(c)], b > c, at));
    }
    pairs.sort_unstable();
    let mut keep = vec![false; all.len()];
    let pairs = pairs.as_chunks::<2>();
    if all.is_empty() || !pairs.1.is_empty() {
        return None;
    }
    for [one, other] in pairs.0 {
        if one.0 != other.0 || one.1 == other.1 {
            return None;
        }
        keep[one.2.min(other.2)] = true;
    }
    let kept = all.iter().zip(keep).filter(|(_, keep)| *keep);
    Some(kept.flat_map(|(corners, _)| *corners).collect())
}

fn faceted(from: &GlbPrimitive) -> GlbPrimitive {
    fn pick<T: Copy>(set: &[T], order: &[u32]) -> Vec<T> {
        if set.is_empty() {
            return Vec::new();
        }
        order.iter().map(|&i| set[i as usize]).collect()
    }
    let order = &from.indices;
    let mut out = GlbPrimitive {
        positions: pick(&from.positions, order),
        normals: Vec::with_capacity(order.len()),
        texcoords: pick(&from.texcoords, order),
        texcoords_1: pick(&from.texcoords_1, order),
        colors: pick(&from.colors, order),
        // Tangents belong to the normals that are missing.
        tangents: Vec::new(),
        joints: pick(&from.joints, order),
        weights: pick(&from.weights, order),
        indices: (0..order.len() as u32).collect(),
        material: from.material,
        morph_targets: from
            .morph_targets
            .iter()
            .map(|t| scene::gltf::GlbMorphTarget {
                positions: pick(&t.positions, order),
                ..Default::default()
            })
            .collect(),
    };
    for [a, b, c] in out.positions.as_chunks::<3>().0 {
        let face = unit(cross(sub(*b, *a), sub(*c, *a)), [0.0, 1.0, 0.0]);
        out.normals.extend([face; 3]);
    }
    out
}

/// The width and height of a PNG or JPEG file.
pub(super) fn picture_size(bytes: &[u8]) -> Result<(u32, u32), String> {
    let (width, height) = if bytes.starts_with(b"\x89PNG") {
        png_size(bytes).map_err(|e| e.to_string())?
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        jpeg_size(bytes).map_err(|e| e.to_string())?
    } else {
        // It says what is wrong with others.
        let picture = decode_picture(bytes)?;
        (picture.width, picture.height)
    };
    (LIMITS.check_dimensions(width, height, 4)).map_err(|e| format!("is too large: {e}"))?;
    Ok((width, height))
}

pub(super) fn decode_picture(bytes: &[u8]) -> Result<Picture, String> {
    let image = if bytes.starts_with(b"\x89PNG") {
        decode_png(bytes, &LIMITS).map_err(|e| e.to_string())?
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        decode_jpeg(bytes, &LIMITS).map_err(|e| e.to_string())?
    } else if File::is_one(bytes) {
        let file = File::open(bytes.to_vec())?;
        return file.pixels(u32::MAX, Kind::Color).map(Picture::new);
    } else if bytes.is_empty() {
        return Err("has no data".into());
    } else {
        return Err("is neither PNG, JPEG nor KTX2".into());
    };
    let Read {
        width,
        height,
        channels,
        sample,
        data,
        ..
    } = image;
    let narrow: Vec<u8> = match sample {
        SampleFormat::U8 => data,
        // The high byte of each number.
        SampleFormat::U16 => data.as_chunks::<2>().0.iter().map(|v| v[1]).collect(),
        other => return Err(format!("has samples of {other:?}")),
    };
    let rgba = match channels {
        1 => narrow.iter().flat_map(|&v| [v, v, v, 255]).collect(),
        2 => {
            let pairs = narrow.as_chunks::<2>().0.iter();
            pairs.flat_map(|&[v, a]| [v, v, v, a]).collect()
        }
        3 => {
            let texels = narrow.as_chunks::<3>().0.iter();
            texels.flat_map(|&[r, g, b]| [r, g, b, 255]).collect()
        }
        _ => narrow,
    };
    Ok(Picture {
        width,
        height,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::one_side;

    #[test]
    fn one_of_two_triangles_that_look_opposite_ways_is_enough() {
        let sheet = [0, 1, 2, 2, 1, 3];
        let turned = |all: &[u32]| all.iter().rev().copied().collect::<Vec<u32>>();
        let both = [&sheet[..], &turned(&sheet)].concat();
        assert_eq!(one_side(&both), Some(sheet.to_vec()));
        // Whichever corner each begins with.
        assert_eq!(one_side(&[4, 5, 6, 6, 5, 4]), Some(vec![4, 5, 6]));
        assert_eq!(one_side(&[4, 5, 6, 5, 4, 6]), Some(vec![4, 5, 6]));
        // One that is there twice from the same side is no pair, nor is one that is alone.
        assert_eq!(one_side(&[4, 5, 6, 5, 6, 4]), None);
        assert_eq!(one_side(&[&both[..], &[7, 8, 9]].concat()), None);
        assert_eq!((one_side(&sheet), one_side(&[])), (None, None));
    }
}
