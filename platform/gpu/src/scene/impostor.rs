//! Flat pictures of a model that stand in for it far away.
//!
//! The model is drawn from many sides into one picture, with its colours, the directions of its
//! surfaces and how much of the light from each way they send on, so that the flat picture is lit
//! as the model. All of it happens on the processor, away from the renderer.
use super::decoded::PictureFile;
use super::model::{
    Geometry, IDENTITY, Image, Model, PackedLook, Part, moved, pack_direction, pack_tangent,
};
use super::{Picture, Rows, Vec3, cross, dot, sub, unit};
use bytemuck::cast_slice;
use picture_blocks::{Kind, Sum};
use scene::gltf::{
    GlbAlphaMode, GlbDiffuseTransmission, GlbMaterial, GlbSampler, GlbTextureInfo,
    GlbTextureTransform,
};
use std::sync::{Arc, OnceLock};

/// Raise this when the same model gets other pictures than before.
const VERSION: u32 = 3;
/// Sides that a model is drawn from: around it, and from how far up, in degrees.
pub(super) const AROUND: usize = 16;
pub(super) const UP: [f32; 3] = [4.0, 34.0, 66.0];
pub(super) const SIDES: usize = AROUND * UP.len();
/// Pixels along a side of the picture of one side.
pub(super) const CELL: usize = 128;
/// Each pixel is made of so many by so many.
const FINE: usize = 2;
const WIDE: usize = CELL * FINE;
/// What is less covered than this has a hole there.
const CUTOFF: f32 = 0.42;

/// Height of the mean of the ways that light can come from. model.wgsl has it too.
const MIDDLE: f32 = 0.4828;

/// The way from the model to whoever sees this side of it.
fn toward(side: usize) -> Vec3 {
    let around = (side % AROUND) as f32 / AROUND as f32 * std::f32::consts::TAU;
    let (up, out) = UP[side / AROUND].to_radians().sin_cos();
    [out * around.sin(), up, out * around.cos()]
}

/// To the right, up, and towards the eye for a picture that is seen from that way.
pub(super) fn facing(toward: Vec3) -> [Vec3; 3] {
    let right = unit([toward[2], 0.0, -toward[0]], [1.0, 0.0, 0.0]);
    [right, cross(toward, right), toward]
}

/// A number above 0 and below 1 that differs from pixel to pixel and from triangle to triangle.
fn luck(x: usize, y: usize, triangle: usize) -> f32 {
    let mixed = [x, y, triangle]
        .into_iter()
        .fold(0x9e37_79b9_u32, |mixed, v| {
            let mixed = (mixed ^ v as u32).wrapping_mul(0x85eb_ca6b);
            mixed ^ (mixed >> 15)
        });
    ((mixed >> 9) as f32 + 0.5) / (1 << 23) as f32
}

/// The side that shows a model best to somebody in this direction.
pub(super) fn side_for(toward: Vec3) -> usize {
    let turn = toward[0].atan2(toward[2]) / std::f32::consts::TAU;
    let around = (turn * AROUND as f32).round().rem_euclid(AROUND as f32) as usize % AROUND;
    let up = toward[1].clamp(-1.0, 1.0).asin().to_degrees();
    let row = UP.windows(2).filter(|pair| up > 0.5 * (pair[0] + pair[1]));
    row.count() * AROUND + around
}

/// Coordinates on a picture that lies on its model like this.
pub(super) fn lying(way: &GlbTextureTransform, uv: [f32; 2]) -> [f32; 2] {
    let (sin, cos) = way.rotation.sin_cos();
    let [u, v] = [uv[0] * way.scale[0], uv[1] * way.scale[1]];
    [
        cos * u + sin * v + way.offset[0],
        cos * v - sin * u + way.offset[1],
    ]
}

/// What tells the colours of an image apart from others.
pub(super) fn sum_of_image(image: &Image) -> Result<Sum, String> {
    match image {
        Image::Pixels(picture) => picture.sum(Kind::Color, u32::MAX),
        Image::File(image) => {
            let sum = image.file.bytes().sum();
            sum.map(|sum| Sum::of_all(&[&sum]))
                .map_err(|e| e.to_string())
        }
    }
}

/// Pictures of ever smaller size, each half as wide as the one before.
pub(super) struct Shrunk(Vec<(usize, usize, Vec<[f32; 4]>)>);

impl Shrunk {
    /// Whether its texels are smaller than pixels that are so far apart in it.
    fn is_crowded(&self, across: f32) -> bool {
        let (width, height, _) = &self.0[0];
        across * (*width.max(height) as f32) > 1.0
    }

    pub(super) fn new(picture: &Picture) -> Self {
        // Close enough to linear light, and quick.
        Self::of(picture, |v| (f32::from(v) / 255.0).powi(2))
    }

    /// `light` says what the bytes of the first three channels stand for.
    pub(super) fn of(picture: &Picture, light: impl Fn(u8) -> f32) -> Self {
        let texels = picture.rgba.as_chunks::<4>().0.iter();
        let first =
            texels.map(|&[r, g, b, a]| [light(r), light(g), light(b), f32::from(a) / 255.0]);
        let size = (picture.width as usize, picture.height as usize);
        let mut all = vec![(size.0, size.1, first.collect::<Vec<_>>())];
        while let Some((width, height, texels)) = all.last()
            && width.max(height) > &1
        {
            let (w, h) = ((width / 2).max(1), (height / 2).max(1));
            let mut next = Vec::with_capacity(w * h);
            for y in 0..h {
                for x in 0..w {
                    let mut sum = [0.0_f32; 4];
                    let mut weight = 0.0;
                    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        let at = (y * 2 + dy).min(height - 1) * width + (x * 2 + dx).min(width - 1);
                        let texel = texels[at];
                        // Holes have no colour of their own.
                        let own = texel[3] + 1e-3;
                        for (sum, value) in sum.iter_mut().zip(&texel[..3]) {
                            *sum += value * own;
                        }
                        weight += own;
                        sum[3] += texel[3] * 0.25;
                    }
                    let [r, g, b, a] = sum;
                    next.push([r / weight, g / weight, b / weight, a]);
                }
            }
            all.push((w, h, next));
        }
        Self(all)
    }

    /// The texel at some coordinates, where a pixel covers `across` of the picture.
    pub(super) fn at(&self, [u, v]: [f32; 2], across: f32) -> [f32; 4] {
        let widest = self.0[0].0.max(self.0[0].1) as f32;
        let level = (across * widest).max(1.0).log2().round() as usize;
        let (width, height, texels) = &self.0[level.min(self.0.len() - 1)];
        let index = |v: f32, count: usize| {
            let at = (v - v.floor()) * count as f32;
            (at as usize).min(count - 1)
        };
        texels[index(v, *height) * width + index(u, *width)]
    }
}

/// A corner of a triangle as the model has it.
#[derive(Clone, Copy)]
struct Corner {
    at: Vec3,
    normal: Vec3,
    uv: [f32; 2],
    color: [f32; 4],
}

fn unpack_direction(packed: u32) -> Vec3 {
    let part = |v: u32| f32::from(v as u16 as i16) / 32767.0;
    let (mut x, mut z) = (part(packed), part(packed >> 16));
    let y = 1.0 - x.abs() - z.abs();
    if y < 0.0 {
        (x, z) = ((1.0 - z.abs()).copysign(x), (1.0 - x.abs()).copysign(z));
    }
    unit([x, y, z], [0.0, 1.0, 0.0])
}

/// Directions keep square to surfaces under this, as long as it stretches evenly.
fn turned(rows: &Rows, v: Vec3) -> Vec3 {
    let out = rows.map(|[x, y, z, _]| x * v[0] + y * v[1] + z * v[2]);
    unit(out, [0.0, 1.0, 0.0])
}

/// The share of light that goes through a material, and the colour it has then as a share of the colour of the material.
/// Where a picture gives that colour, it is taken to be the same as for the material itself.
fn through(material: &GlbMaterial) -> (f32, Vec3) {
    let Some(leaf) = &material.diffuse_transmission else {
        return (0.0, [0.0; 3]);
    };
    if leaf.color_texture.is_some() || material.base_color_texture.is_some() {
        return (leaf.factor, leaf.color);
    }
    let own = material.base_color_factor;
    let share = |k: usize| (leaf.color[k] / own[k].max(1e-3)).min(4.0);
    (leaf.factor, std::array::from_fn(share))
}

struct Pixel {
    deep: f32,
    color: Vec3,
    normal: Vec3,
    /// How much of the light that falls on it it sends back, and through to its other side.
    leaf: [f32; 2],
}

/// The picture of all sides while it is drawn.
struct Canvas {
    color: Vec<[f32; 4]>,
    normal: Vec<Vec3>,
    answer: Vec<[f32; 4]>,
    width: usize,
}

impl Model {
    fn corner(&self, part: &Part, index: u32) -> Corner {
        let i = index as usize;
        let place = if part.skinned {
            // Where its strongest joint has it. Plants hardly bend.
            let bound = self.skin.get(i).copied().unwrap_or_default();
            let strongest = (0..4).max_by_key(|k| bound[4 + k]).unwrap_or(0);
            let joint = self.rest.get(usize::from(bound[strongest]));
            *joint.unwrap_or(&IDENTITY)
        } else {
            part.transform
        };
        let look = self.looks[i];
        let channel = |k: u32| {
            let v = (look.color >> (8 * k) & 255) as f32 / 255.0;
            if k == 3 { v } else { v * v }
        };
        let map = self.materials[part.material].base_color_texture;
        let second = map.is_some_and(|map| map.tex_coord == 1);
        let [a, b, c, d] = look.uv;
        Corner {
            at: moved(&place, self.positions[i]),
            normal: turned(&place, unpack_direction(self.frames[i][0])),
            uv: if second { [c, d] } else { [a, b] },
            color: [channel(0), channel(1), channel(2), channel(3)],
        }
    }

    /// Flat pictures of this model from all sides, as a model of its own: a square for each side
    /// around the origin, seen from +Z, which [`side_for`] chooses among. The whole is as large as
    /// the sphere from [`Self::bounds`]. The pictures are not drawn if their compressed form is known
    /// already when they go to the graphics card.
    pub fn impostor(&self) -> Self {
        let radius = self.bounds().1.max(1e-3);
        let (columns, rows) = (AROUND, UP.len());
        let mut rough = (0.0, 0.0);
        let (mut leaf, mut leaf_color) = (0.0, [0.0; 3]);
        for part in &self.parts {
            let weight = part.geometry.indices as f32;
            rough.0 += self.materials[part.material].roughness_factor.max(0.4) * weight;
            rough.1 += weight;
            let (own, color) = through(&self.materials[part.material]);
            leaf += own * weight;
            leaf_color = std::array::from_fn(|k| leaf_color[k] + color[k] * own * weight);
        }
        let map = |index| GlbTextureInfo {
            index,
            tex_coord: 0,
            transform: Default::default(),
        };
        let material = GlbMaterial {
            base_color_texture: Some(map(0)),
            normal_texture: Some(map(1)),
            occlusion_texture: Some(map(2)),
            metallic_factor: 0.0,
            roughness_factor: if rough.1 > 0.0 {
                rough.0 / rough.1
            } else {
                0.9
            },
            // Of its own colour, see `through`.
            diffuse_transmission: (leaf > 0.0).then(|| GlbDiffuseTransmission {
                factor: leaf / rough.1,
                texture: None,
                color: leaf_color.map(|v| v / leaf),
                color_texture: Some(map(0)),
            }),
            alpha_mode: GlbAlphaMode::Mask,
            alpha_cutoff: CUTOFF,
            ..Default::default()
        };
        let mut model = Self {
            positions: Vec::new(),
            frames: Vec::new(),
            looks: Vec::new(),
            indices: Vec::new(),
            skin: Vec::new(),
            deltas: Vec::new(),
            parts: Vec::new(),
            materials: vec![material],
            samplers: vec![GlbSampler::default(); 3],
            textures: vec![Some(0), Some(1), Some(2)],
            images: self.flat_pictures(),
            rest: Vec::new(),
            weights: 0,
            flat: true,
        };
        for side in 0..SIDES {
            let first = model.positions.len() as u32;
            let (column, row) = (side % columns, side / columns);
            for (x, y) in [(0.0_f32, 0.0_f32), (0.0, 1.0), (1.0, 1.0), (1.0, 0.0)] {
                let at = |v: f32| (v * 2.0 - 1.0) * radius;
                model.positions.push([at(x), -at(y), 0.0]);
                model.frames.push([
                    pack_direction([0.0, 0.0, 1.0]),
                    pack_tangent([1.0, 0.0, 0.0, 1.0]),
                ]);
                let uv = [
                    (column as f32 + x) / columns as f32,
                    (row as f32 + y) / rows as f32,
                ];
                model.looks.push(PackedLook {
                    uv: [uv[0], uv[1], 0.0, 0.0],
                    color: u32::MAX,
                });
            }
            let first_index = model.indices.len() as u32;
            model.indices.extend([0, 1, 2, 0, 2, 3].map(|n| first + n));
            model.parts.push(Part {
                geometry: Geometry {
                    first_index,
                    indices: 6,
                    first_vertex: first,
                    vertices: 4,
                    targets: 0,
                    deltas: 0,
                    center: [0.0; 3],
                    radius: radius * std::f32::consts::SQRT_2,
                    half: [radius, radius, 0.0],
                    reach: Vec::new(),
                    joints: Vec::new(),
                    tangents: true,
                    ends: false,
                },
                material: 0,
                transform: IDENTITY,
                skinned: false,
                weights: Vec::new(),
                first_weight: 0,
            });
        }
        model
    }

    /// The share of light that goes through all of it.
    fn through(&self) -> f32 {
        let (mut sum, mut all) = (0.0, 0.0);
        for part in &self.parts {
            let weight = part.geometry.indices as f32;
            sum += through(&self.materials[part.material]).0 * weight;
            all += weight;
        }
        if all > 0.0 { sum / all } else { 0.0 }
    }

    /// Its colours and directions from all sides.
    fn flat_pictures(&self) -> Vec<Option<Image>> {
        let name = self.looks_like();
        let size = ((AROUND * CELL) as u32, (UP.len() * CELL) as u32);
        let model = Arc::new(self.clone());
        let both = Arc::new(OnceLock::new());
        let picture = |which: usize| {
            let (model, both) = (model.clone(), both.clone());
            let draw = move || Ok(both.get_or_init(|| model.draw_all())[which].clone());
            let name = [&name[..], &[which as u8]].concat();
            let file = PictureFile::drawn(&name, size, draw);
            Some(Image::Pixels(Arc::new(file)))
        };
        [0, 1, 2].map(picture).into()
    }

    /// Whether an image is the colour of something. Only these are looked at, and the others would
    /// have to be unpacked for nothing.
    fn colors_something(&self, image: usize) -> bool {
        self.parts.iter().any(|part| {
            let map = self.materials[part.material].base_color_texture;
            map.is_some_and(|map| self.textures[map.index] == Some(image))
        })
    }

    /// A name for all that its flat pictures show.
    fn looks_like(&self) -> Vec<u8> {
        let images = self.images.iter().enumerate();
        let images = images.filter(|(at, _)| self.colors_something(*at));
        let images: Vec<_> = images
            .map(|(at, image)| (at, image.as_ref().map(sum_of_image)))
            .collect();
        let rest = (&self.parts, &self.materials, &self.samplers, &self.textures);
        let rest = format!("{VERSION} {images:?} {rest:?}");
        let sum = Sum::of_all(&[
            rest.as_bytes(),
            cast_slice(&self.positions),
            cast_slice(&self.frames),
            cast_slice(&self.looks),
            cast_slice(&self.indices),
            cast_slice(&self.skin),
            cast_slice(&self.rest),
        ]);
        format!("flat pictures {sum:?}").into_bytes()
    }

    /// Draws it from all sides.
    fn draw_all(&self) -> [Picture; 3] {
        let (center, radius) = self.bounds();
        let radius = radius.max(1e-3);
        let (width, height) = (AROUND * CELL, UP.len() * CELL);
        let mut canvas = Canvas {
            color: vec![[0.0; 4]; width * height],
            normal: vec![[0.0, 0.0, 1.0]; width * height],
            answer: vec![[0.0; 4]; width * height],
            width,
        };
        let pictures: Vec<Option<Shrunk>> = (self.images.iter().enumerate())
            .map(|(at, image)| {
                let image = image.as_ref().filter(|_| self.colors_something(at))?;
                Some(Shrunk::new(image.colors()))
            })
            .collect();
        let sides: Vec<_> = (0..SIDES)
            .map(|side| self.draw_side(side, (center, radius), &pictures, &mut canvas))
            .collect();
        canvas.answer(&sides, radius, self.through());
        for side in 0..SIDES {
            canvas.spread([side % AROUND * CELL, side / AROUND * CELL]);
        }
        canvas.pictures(height)
    }

    fn draw_side(
        &self,
        side: usize,
        (center, radius): (Vec3, f32),
        pictures: &[Option<Shrunk>],
        canvas: &mut Canvas,
    ) -> Vec<Option<Pixel>> {
        let axes = facing(toward(side));
        let scale = WIDE as f32 / (2.0 * radius);
        let mut pixels: Vec<Option<Pixel>> = Vec::new();
        pixels.resize_with(WIDE * WIDE, || None);
        for part in &self.parts {
            let material = &self.materials[part.material];
            let picture = (material.base_color_texture)
                .and_then(|map| pictures.get(self.textures[map.index]?)?.as_ref());
            let way = material.base_color_texture.map(|map| map.transform);
            let range =
                part.geometry.first_index..part.geometry.first_index + part.geometry.indices;
            let indices = &self.indices[range.start as usize..range.end as usize];
            let (through, tone) = through(material);
            let tone = tone.iter().sum::<f32>() / 3.0;
            let leafy = material
                .diffuse_transmission
                .is_some_and(|l| l.factor > 0.0);
            for (number, triangle) in indices.as_chunks::<3>().0.iter().enumerate() {
                let corners = triangle.map(|index| self.corner(part, index));
                // Pixels to the right and down, and how near it is.
                let flat = corners.map(|corner| {
                    let away = sub(corner.at, center);
                    [
                        dot(away, axes[0]) * scale + WIDE as f32 * 0.5,
                        WIDE as f32 * 0.5 - dot(away, axes[1]) * scale,
                        dot(away, axes[2]),
                    ]
                });
                let [a, b, c] = flat;
                let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
                // Down is positive, so that the front has a negative one.
                if area.abs() < 1e-6 || (area > 0.0 && !material.double_sided) {
                    continue;
                }
                let [p, q, r] = corners.map(|corner| corner.uv);
                let shown = (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0]);
                let across = (shown / area).abs().sqrt();
                let ends = |k: usize| {
                    let low = a[k].min(b[k]).min(c[k]).floor().max(0.0);
                    let high = a[k].max(b[k]).max(c[k]).ceil().min(WIDE as f32);
                    low as usize..high.max(0.0) as usize
                };
                for y in ends(1) {
                    for x in ends(0) {
                        let at = [x as f32 + 0.5, y as f32 + 0.5];
                        let edge = |a: Vec3, b: Vec3| {
                            (b[0] - a[0]) * (at[1] - a[1]) - (b[1] - a[1]) * (at[0] - a[0])
                        };
                        let parts = [edge(b, c), edge(c, a), edge(a, b)].map(|e| e / area);
                        if parts.iter().any(|part| *part < 0.0) {
                            continue;
                        }
                        let mix = |values: [f32; 3]| -> f32 {
                            values.iter().zip(parts).map(|(v, p)| v * p).sum()
                        };
                        let deep = mix(flat.map(|corner| corner[2]));
                        let slot = &mut pixels[y * WIDE + x];
                        if slot.as_ref().is_some_and(|known| known.deep >= deep) {
                            continue;
                        }
                        let mut uv = [0, 1].map(|k| mix(corners.map(|corner| corner.uv[k])));
                        if let Some(way) = &way {
                            uv = lying(way, uv);
                        }
                        let texel = picture.map_or([1.0; 4], |picture| picture.at(uv, across));
                        let own = |k: usize| {
                            let tint = mix(corners.map(|corner| corner.color[k]));
                            texel[k] * tint * material.base_color_factor[k]
                        };
                        let least = match material.alpha_mode {
                            GlbAlphaMode::Opaque => 0.0,
                            GlbAlphaMode::Mask => material.alpha_cutoff,
                            GlbAlphaMode::Blend => 0.5,
                        };
                        // As in cutout.wgsl: what is smaller than a pixel covers a share of it, and
                        // must neither grow together nor vanish.
                        let least = if leafy && picture.is_some_and(|p| p.is_crowded(across)) {
                            luck(x, y, number)
                        } else {
                            least
                        };
                        if own(3) < least {
                            continue;
                        }
                        let normal: Vec3 =
                            std::array::from_fn(|k| mix(corners.map(|corner| corner.normal[k])));
                        // Leaves show the side that faces the eye.
                        let turn = if dot(normal, axes[2]) < 0.0 && material.double_sided {
                            -1.0
                        } else {
                            1.0
                        };
                        let normal =
                            unit(axes.map(|axis| dot(normal, axis) * turn), [0.0, 0.0, 1.0]);
                        *slot = Some(Pixel {
                            deep,
                            color: [own(0), own(1), own(2)],
                            normal,
                            leaf: [1.0 - through, through * tone],
                        });
                    }
                }
            }
        }
        let corner = [side % AROUND * CELL, side / AROUND * CELL];
        for y in 0..CELL {
            for x in 0..CELL {
                let (mut color, mut normal, mut count) = ([0.0_f32; 3], [0.0_f32; 3], 0.0);
                for i in 0..FINE * FINE {
                    let at = (y * FINE + i / FINE) * WIDE + x * FINE + i % FINE;
                    if let Some(pixel) = &pixels[at] {
                        color = std::array::from_fn(|k| color[k] + pixel.color[k]);
                        normal = std::array::from_fn(|k| normal[k] + pixel.normal[k]);
                        count += 1.0;
                    }
                }
                if count > 0.0 {
                    let at = (corner[1] + y) * canvas.width + corner[0] + x;
                    let [r, g, b] = color.map(|v| v / count);
                    canvas.color[at] = [r, g, b, count / (FINE * FINE) as f32];
                    canvas.normal[at] = unit(normal, [0.0, 0.0, 1.0]);
                }
            }
        }
        pixels
    }
}

impl Canvas {
    /// Works out how much of the light from each way every pixel sends on: what falls on its leaves from there, and
    /// only if that place was seen when the side from there was drawn. Keeps the mean of all ways, and how much more
    /// it is to the right, upwards and towards the eye. `leaf` is the share of light that goes through all of it.
    fn answer(&mut self, sides: &[Vec<Option<Pixel>>], radius: f32, leaf: f32) {
        let scale = WIDE as f32 / (2.0 * radius);
        let views: Vec<_> = (0..SIDES).map(|side| facing(toward(side))).collect();
        // The share of the sky that each row of sides stands for ends halfway to the next.
        let middles = UP.windows(2);
        let middles = middles.map(|pair| (0.5 * (pair[0] + pair[1])).to_radians().sin());
        let edges: Vec<f32> = [0.0].into_iter().chain(middles).chain([1.0]).collect();
        let share = |side: usize| {
            let row = side / AROUND;
            (edges[row + 1] - edges[row]) / AROUND as f32
        };
        let off = |side: usize| {
            let [x, y, z] = views[side][2];
            [x, y - MIDDLE, z]
        };
        let vary: Vec3 = std::array::from_fn(|k| {
            let all = (0..SIDES).map(|side| share(side) * off(side)[k].powi(2));
            all.sum()
        });
        let ways: Vec<(f32, Vec3)> = (0..SIDES)
            .map(|side| {
                let (share, off) = (share(side), off(side));
                (share, std::array::from_fn(|k| share * off[k] / vary[k]))
            })
            .collect();
        // What is a pixel or two away may be the same leaf.
        let near = 2.5 / scale;
        for (side, pixels) in sides.iter().enumerate() {
            let axes = views[side];
            // The other ways as this side has them.
            let turned: Vec<Vec3> = (views.iter())
                .map(|view| axes.map(|axis| dot(view[2], axis)))
                .collect();
            for (x, y) in (0..CELL * CELL).map(|i| (i % CELL, i / CELL)) {
                let (mut mean, mut lean, mut all) = (0.0, [0.0; 3], 0.0);
                for i in 0..FINE * FINE {
                    let (px, py) = (x * FINE + i % FINE, y * FINE + i / FINE);
                    let Some(pixel) = &pixels[py * WIDE + px] else {
                        continue;
                    };
                    let across = (px as f32 + 0.5 - WIDE as f32 * 0.5) / scale;
                    let up = (WIDE as f32 * 0.5 - py as f32 - 0.5) / scale;
                    let place: Vec3 = std::array::from_fn(|k| {
                        axes[0][k] * across + axes[1][k] * up + axes[2][k] * pixel.deep
                    });
                    // Bright leaves count for more, as they are what one sees.
                    let bright = 0.01 + pixel.color.iter().sum::<f32>();
                    all += bright;
                    let [kept, passed] = pixel.leaf.map(|v| v * bright / (1.0 - leaf).max(0.05));
                    let ways = views.iter().zip(&turned).zip(&ways).zip(sides);
                    for (((view, way), (share, slope)), seen) in ways {
                        let facing = dot(pixel.normal, *way);
                        let light = if facing > 0.0 { kept } else { -passed } * facing;
                        if light <= 0.0 {
                            continue;
                        }
                        let x = dot(place, view[0]) * scale + WIDE as f32 * 0.5;
                        let y = WIDE as f32 * 0.5 - dot(place, view[1]) * scale;
                        let [x, y] = [x, y].map(|v| (v.max(0.0) as usize).min(WIDE - 1));
                        let open = (seen[y * WIDE + x].as_ref())
                            .is_none_or(|hides| hides.deep <= dot(place, view[2]) + near);
                        if open {
                            mean += share * light;
                            lean = std::array::from_fn(|k| lean[k] + slope[k] * light);
                        }
                    }
                }
                if all > 0.0 {
                    let at = (side / AROUND * CELL + y) * self.width + side % AROUND * CELL + x;
                    let [right, above, ahead] = axes.map(|axis| dot(lean, axis) / all);
                    self.answer[at] = [mean / all, right, above, ahead];
                }
            }
        }
    }

    /// Gives the holes of a side the colours around them, so that smaller sizes have no dark rims.
    fn spread(&mut self, [left, top]: [usize; 2]) {
        let index = |x: usize, y: usize| (top + y) * self.width + left + x;
        let cells = || (0..CELL * CELL).map(|i| (i % CELL, i / CELL));
        let mut known: Vec<bool> = cells()
            .map(|(x, y)| self.color[index(x, y)][3] > 0.0)
            .collect();
        for _ in 0..12 {
            let mut new = Vec::new();
            for (x, y) in cells().filter(|(x, y)| !known[y * CELL + x]) {
                let (mut color, mut normal, mut count) = ([0.0; 3], [0.0; 3], 0.0_f32);
                let mut answer = [0.0; 4];
                for (nx, ny) in [
                    (x.wrapping_sub(1), y),
                    (x + 1, y),
                    (x, y.wrapping_sub(1)),
                    (x, y + 1),
                ] {
                    if nx < CELL && ny < CELL && known[ny * CELL + nx] {
                        let at = index(nx, ny);
                        color = std::array::from_fn(|k| color[k] + self.color[at][k]);
                        normal = std::array::from_fn(|k| normal[k] + self.normal[at][k]);
                        answer = std::array::from_fn(|k| answer[k] + self.answer[at][k]);
                        count += 1.0;
                    }
                }
                if count > 0.0 {
                    new.push((
                        x,
                        y,
                        color.map(|v| v / count),
                        normal,
                        answer.map(|v| v / count),
                    ));
                }
            }
            for (x, y, [r, g, b], normal, answer) in new {
                let at = index(x, y);
                self.color[at] = [r, g, b, 0.0];
                self.normal[at] = unit(normal, [0.0, 0.0, 1.0]);
                self.answer[at] = answer;
                known[y * CELL + x] = true;
            }
        }
    }

    fn pictures(&self, height: usize) -> [Picture; 3] {
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let srgb = |v: f32| byte(v.max(0.0).sqrt());
        let color = self.color.iter();
        let color = color.flat_map(|&[r, g, b, a]| [srgb(r), srgb(g), srgb(b), byte(a)]);
        let normal = self.normal.iter();
        let normal = normal.flat_map(|n| {
            let [x, y, z] = n.map(|v| byte(v * 0.5 + 0.5));
            [x, y, z, 255]
        });
        let answer = self.answer.iter();
        let answer = answer.flat_map(|[mean, lean @ ..]| {
            let [x, y, z] = lean.map(|v| byte(v * 0.25 + 0.5));
            [byte(*mean), x, y, z]
        });
        [color.collect(), normal.collect(), answer.collect()].map(|rgba| Picture {
            width: self.width as u32,
            height: height as u32,
            rgba,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_pictures_are_named_after_what_they_show() {
        let model = super::super::cuts::tests::waves(20);
        let names = |model: &Model| {
            let sum = |image: Option<Image>| match image {
                Some(Image::Pixels(picture)) => picture.sum(Kind::Color, u32::MAX).unwrap(),
                _ => panic!("no picture"),
            };
            let all = model.impostor().images.into_iter().map(sum);
            all.collect::<Vec<_>>()
        };
        let first = names(&model);
        assert_ne!(first[0], first[1]);
        assert_eq!(first, names(&model.clone()));
        let mut moved = model.clone();
        moved.positions[3][1] += 1e-4;
        let mut painted = model;
        let last = painted.materials.len() - 1;
        painted.materials[last].base_color_factor = [0.5, 1.0, 1.0, 1.0];
        assert_ne!(names(&moved)[0], first[0]);
        assert_ne!(names(&painted)[0], first[0]);
    }

    #[test]
    fn every_side_is_the_best_for_its_own_direction() {
        for side in 0..SIDES {
            assert_eq!(side_for(toward(side)), side);
            let [right, up, ahead] = facing(toward(side));
            assert!(dot(right, up).abs() < 1e-6 && dot(up, ahead).abs() < 1e-6);
            assert!(up[1] > 0.0 && right[1] == 0.0);
        }
        assert_eq!(side_for([0.0, -0.3, 1.0]), 0, "from below, the lowest");
        assert_eq!(side_for([0.0, 1.0, 0.0]) / AROUND, UP.len() - 1);
    }
}
