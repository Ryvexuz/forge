//! What rays of bounced light see of a model or a ground: few triangles, each in one colour.
use super::super::glows::{self, Panels, Patch, Spot};
use super::super::levels::{AllVertices, BY, Level, in_light};
use super::super::model::{
    Model, Picture, after, maps_of, moved, pack_direction, stretch, unpack_direction,
};
use super::super::texture::half;
use super::super::{Mesh, Rows, Vec3, cross, dot, sub, unit};
use super::back;
use super::swatch::{Skin, Swatch};
use super::tree::{DEEPEST, HELD, Quad, Span, around, grow, parted};
use bytemuck::{Pod, Zeroable};
use materials::{Average, Sides};
use scene::gltf::{GlbAlphaMode, GlbTextureInfo, GlbWrap};
use std::ops::Range;
use std::sync::{Arc, OnceLock};

/// How far it may stray from the model: as a part of its radius, and in metres.
const STRAYS: (f32, f32) = (0.02, 0.08);
/// With more triangles than this it is in several pieces, each of what is close together, so that the card can do
/// without those far away.
const MOST: usize = 40_000;
/// All pieces of a model have no more triangles than this if any version of the model has fewer.
const MOST_IN_ALL: usize = 800_000;
/// With at least as many triangles as this, leaves are a crown, see [`Body::of_model`].
const CROWN: usize = 256;
/// Sides of the pictures that colours are taken from.
const SMALL: usize = 32;

/// As in trace.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub(super) struct Triangle {
    pub a: Vec3,
    /// The square root of each part, and how much of it is there.
    pub color: u32,
    pub b: Vec3,
    /// Light that it gives off, see [`pack_light`].
    pub glow: u32,
    pub c: Vec3,
    /// [`BOTH`] and [`LAMP`], and in the upper three bytes what comes through of the light that falls on the other
    /// side, as in `color`.
    pub both: u32,
}

/// It has two outsides.
pub(super) const BOTH: u32 = 1;
/// A lamp gives its light, so to probes it is dark. Smooth surfaces show it.
pub(super) const LAMP: u32 = 2;

/// Triangles in a tree, in the space of what they are of.
#[derive(Debug)]
pub(in super::super) struct Shape {
    pub(super) quads: Vec<Quad>,
    /// The box around all of it.
    around: Span,
    pub(super) triangles: Vec<Triangle>,
    /// What each of them looks like from near, or nothing if the colour is all there is. Names in it are places in
    /// `swatches`.
    pub(super) skins: Vec<Skin>,
    pub(super) swatches: Arc<[Arc<Swatch>]>,
    /// Lamps for what glows of itself and is small. The triangles themselves count as dark then.
    pub(in super::super) glows: Vec<Patch>,
    /// The same if all of it glowed.
    evenly: OnceLock<Vec<Patch>>,
    /// Which material of the model each triangle has. Empty for what is not a model.
    materials: Vec<u32>,
}

/// A part of a [`Body`].
#[derive(Debug)]
pub(in super::super) struct Limb {
    pub shape: Arc<Shape>,
    pub hangs: Option<Hangs>,
}

/// What moves a part of a model, such as a lantern in the wind.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in super::super) struct Hangs {
    joint: u32,
    /// Undoes what the joint does at rest, which is where the part has its triangles.
    back: Rows,
}

/// All of a model, as rays see it.
#[derive(Debug)]
pub(in super::super) struct Body {
    /// The first of all that hang on the same has the lamps for them.
    pub limbs: Vec<Limb>,
    /// What each material looks like on the whole, once somebody asked.
    tones: OnceLock<Vec<Average>>,
}

/// Three numbers with nine bits each and the exponent that they share, as graphics cards have them.
pub(super) fn pack_light(light: Vec3) -> u32 {
    let light = light.map(|v| v.clamp(0.0, 65408.0));
    let most = light.into_iter().fold(0.0, f32::max);
    if most.is_nan() || most < 1e-5 {
        return 0;
    }
    let mut exponent = most.log2().floor() as i32 + 1;
    if (most * (9.0 - exponent as f32).exp2()).round() >= 512.0 {
        exponent += 1;
    }
    let exponent = exponent.clamp(-15, 16);
    let part = |v: f32| (v * (9.0 - exponent as f32).exp2()).round().min(511.0) as u32;
    let [r, g, b] = light.map(part);
    r | g << 9 | b << 18 | ((exponent + 15) as u32) << 27
}

/// What [`pack_light`] has packed.
fn unpack_light(bits: u32) -> Vec3 {
    let scale = ((bits >> 27) as f32 - 24.0).exp2();
    [0, 9, 18].map(|shift| (bits >> shift & 511) as f32 * scale)
}

fn unpack_color(bits: u32) -> Vec3 {
    let parts = bits.to_le_bytes();
    std::array::from_fn(|k| (f32::from(parts[k]) / 255.0).powi(2))
}

pub(super) fn pack_color(color: Vec3, there: f32) -> u32 {
    super::super::renderer::tint(color.map(|v| v.min(1.0)), there)
}

/// The colour that a picture has on the whole, in linear light.
pub(in super::super) fn mean(picture: &Picture) -> Vec3 {
    let [r, g, b, _] = whole(picture, true);
    [r, g, b]
}

/// What a picture has on the whole. One with colours counts as linear light.
pub(in super::super) fn whole(picture: &Picture, colors: bool) -> [f32; 4] {
    let plain = |value: u8| f32::from(value) / 255.0;
    Small::new(picture, if colors { linear } else { plain }).whole
}

/// A picture with so few pixels that one of them stands for the area around it.
pub(super) struct Small {
    width: usize,
    height: usize,
    /// Linear, with alpha.
    pixels: Vec<[f32; 4]>,
    whole: [f32; 4],
}

fn linear(value: u8) -> f32 {
    let v = f32::from(value) / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

impl Small {
    fn new(picture: &Picture, read: fn(u8) -> f32) -> Self {
        Self::within_side(picture, read, SMALL)
    }

    /// A picture of colours, with so many pixels along a side at most.
    pub(super) fn of_side(picture: &Picture, side: usize) -> Self {
        Self::within_side(picture, linear, side)
    }

    fn within_side(picture: &Picture, read: fn(u8) -> f32, side: usize) -> Self {
        let (wide, high) = (picture.width as usize, picture.height as usize);
        let (width, height) = (wide.min(side), high.min(side));
        let table: [f32; 256] = std::array::from_fn(|i| read(i as u8));
        let texels = picture.rgba.as_chunks::<4>().0;
        let mut pixels = Vec::with_capacity(width * height);
        for row in 0..height {
            for column in 0..width {
                let across = column * wide / width..(column + 1) * wide / width;
                let down = row * high / height..(row + 1) * high / height;
                // Of large areas every few rows and columns do.
                let steps = [across.len(), down.len()].map(|n| (n / 8).max(1));
                let (mut sum, mut count) = ([0.0; 4], 0.0);
                for y in down.step_by(steps[1]) {
                    for x in across.clone().step_by(steps[0]) {
                        let [r, g, b, a] = texels[y * wide + x];
                        let own = [
                            table[r as usize],
                            table[g as usize],
                            table[b as usize],
                            f32::from(a) / 255.0,
                        ];
                        sum = std::array::from_fn(|k| sum[k] + own[k]);
                        count += 1.0;
                    }
                }
                pixels.push(sum.map(|v| v / count));
            }
        }
        let mut whole = [0.0; 4];
        for pixel in &pixels {
            whole = std::array::from_fn(|k| whole[k] + pixel[k] / pixels.len() as f32);
        }
        Self {
            width,
            height,
            pixels,
            whole,
        }
    }

    /// The one at a place from nought to one.
    pub(super) fn pixel(&self, u: f32, v: f32) -> [f32; 4] {
        let place = |at: f32, count: usize| ((at * count as f32) as usize).min(count - 1);
        self.pixels[place(v, self.height) * self.width + place(u, self.width)]
    }

    /// Its colour in a triangle with these corners.
    fn within(&self, corners: [[f32; 2]; 3], wrap: [GlbWrap; 2]) -> [f32; 4] {
        let [a, b, c] = corners;
        let across = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if across.is_nan() || across.abs() > 0.2 {
            return self.whole;
        }
        let place = |k: usize, count: usize| {
            let at = (a[k] + b[k] + c[k]) / 3.0;
            let at = match wrap[k] {
                GlbWrap::Repeat => at.rem_euclid(1.0),
                GlbWrap::Mirror => 1.0 - (at.rem_euclid(2.0) - 1.0).abs(),
                GlbWrap::Clamp => at.clamp(0.0, 1.0),
            };
            ((at * count as f32) as usize).min(count - 1)
        };
        self.pixels[place(1, self.height) * self.width + place(0, self.width)]
    }
}

impl Body {
    /// Without what hangs on several joints at once, which bends. `None` when there is nothing else that light
    /// could fall on.
    pub(in super::super) fn of_model(
        model: &Model,
        vertices: &AllVertices,
        indices: &[u32],
        levels: &[Level],
    ) -> Option<Self> {
        // What a figure carries is not worth it without the figure.
        if model.flat || model.parts.iter().all(|part| part.skinned) {
            return None;
        }
        // Light meets both sides of a leaf, as if there were a triangle for each.
        let sides = |part: &super::super::model::Part| 1 + usize::from(part.geometry.twins);
        let most = (STRAYS.0 * model.bounds().1).min(STRAYS.1) / in_light(BY, model);
        let count = |level: &Level| {
            let parts = level.parts.iter().zip(&model.parts);
            let parts = parts.map(|((_, count), part)| *count as usize * sides(part));
            parts.sum::<usize>() / 3
        };
        let level = (levels.iter().rev().find(|level| level.error <= most))
            .filter(|level| count(level) <= MOST_IN_ALL)
            .or_else(|| {
                let all = model.parts.iter();
                let all = all.map(|part| part.geometry.indices as usize * sides(part));
                let many = all.sum::<usize>() / 3 > MOST_IN_ALL;
                let fewer = levels.iter().find(|level| count(level) <= MOST_IN_ALL);
                fewer.filter(|_| many).or(levels.last().filter(|_| many))
            });

        let mut small: Vec<Option<Small>> = model.images.iter().map(|_| None).collect();
        // For each image the place of its swatch among those of the model.
        let mut tiles: Vec<Option<u32>> = vec![None; model.images.len()];
        let mut swatches = Vec::new();
        let mut limbs = Sorted::new();
        for (at, part) in model.parts.iter().enumerate() {
            let hangs = match &part.geometry.joints[..] {
                _ if !part.skinned => None,
                [(joint, ..)] => {
                    let Some(back) = back(&model.rest[*joint as usize]) else {
                        continue;
                    };
                    Some(Hangs {
                        joint: *joint,
                        back,
                    })
                }
                _ => continue,
            };
            let place = hangs.map_or(&part.transform, |h| &model.rest[h.joint as usize]);
            let material = &model.materials[part.material];
            let through = material.transmission.is_some_and(|t| t.factor > 0.5);
            if material.alpha_mode == GlbAlphaMode::Blend || through {
                continue;
            }
            let maps = maps_of(material);
            let shape = &part.geometry;
            let (first, count) = level.map_or((shape.first_index, shape.indices), |l| l.parts[at]);
            let own = &indices[first as usize..(first + count) as usize];
            let both: Vec<u32>;
            let own = if shape.twins {
                let turned = own
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .flat_map(|[a, b, c]| [*c, *b, *a]);
                both = own.iter().copied().chain(turned).collect();
                &both
            } else {
                own
            };
            // Colour, glow, and how much of the light comes through leaves, as in `maps_of`.
            for info in [maps[0], maps[4], maps[17], maps[18]].into_iter().flatten() {
                if let Some(image) = model.textures[info.index]
                    && let Some(picture) = &model.images[image]
                {
                    small[image].get_or_insert_with(|| Small::new(picture.colors(), linear));
                }
            }
            let tile = maps[0].and_then(|info| {
                let image = model.textures[info.index]?;
                let picture = model.images[image].as_ref()?;
                Some(*tiles[image].get_or_insert_with(|| {
                    swatches.push(Arc::new(Swatch::new(picture.colors())));
                    swatches.len() as u32 - 1
                }))
            });
            let lies = |info: &GlbTextureInfo, corners: [u32; 3]| {
                corners.map(|i| {
                    let uv = vertices.looks[i as usize].uv;
                    let uv = if info.tex_coord == 1 {
                        [uv[2], uv[3]]
                    } else {
                        [uv[0], uv[1]]
                    };
                    let turn = &info.transform;
                    let (s, c) = turn.rotation.sin_cos();
                    let [u, v] = [uv[0] * turn.scale[0], uv[1] * turn.scale[1]];
                    [
                        c * u + s * v + turn.offset[0],
                        c * v - s * u + turn.offset[1],
                    ]
                })
            };
            let shown = |map: Option<GlbTextureInfo>, corners: [u32; 3]| {
                let info = map?;
                let small = small[model.textures[info.index]?].as_ref()?;
                let uvs = lies(&info, corners);
                Some(small.within(uvs, model.samplers[info.index].wrap))
            };
            let glow = material
                .emissive_factor
                .map(|v| v * material.emissive_strength);
            let cut = material.alpha_mode == GlbAlphaMode::Mask;
            // Of a heap of leaves that are there by a third, a third are there. To light that goes through all of
            // it this is the same, and rays have less to look at.
            let crown = material.diffuse_transmission.is_some() && own.len() / 3 >= CROWN;
            let mut owed = 0.5;
            let bent = cofactors(place);
            let Heap {
                triangles,
                materials,
                skins,
            } = heap(&mut limbs, hangs);
            for corners in own.as_chunks::<3>().0 {
                let [a, b, c] = corners.map(|i| moved(place, vertices.positions[i as usize]));
                let across = cross(sub(b, a), sub(c, a));
                let area = dot(across, across);
                if area.is_nan() || area <= 0.0 {
                    continue;
                }
                let texel = shown(maps[0], *corners).unwrap_or([1.0; 4]);
                let painted: [Vec3; 3] = corners.map(|i| {
                    let packed = vertices.looks[i as usize].color.to_le_bytes();
                    std::array::from_fn(|k| (f32::from(packed[k]) / 255.0).powi(2))
                });
                let factor = material.base_color_factor;
                let paint: Vec3 = std::array::from_fn(|k| {
                    factor[k] * (painted[0][k] + painted[1][k] + painted[2][k]) / 3.0
                });
                let color: Vec3 = std::array::from_fn(|k| texel[k] * paint[k]);
                let light = shown(maps[4], *corners).unwrap_or([1.0; 4]);
                let mut there = if cut { factor[3] * texel[3] } else { 1.0 };
                // Leaves and what has holes are often made to be drawn from one side, but nothing is ever inside of them.
                let sheet = material.double_sided
                    || material.diffuse_transmission.is_some()
                    || there < 0.95;
                if crown {
                    owed += there.min(1.0);
                    if owed < 1.0 {
                        continue;
                    }
                    (owed, there) = (owed - 1.0, 1.0);
                }
                // As in model.wgsl.
                let (kept, leaf) = material.diffuse_transmission.map_or((1.0, 0), |leaf| {
                    let share = leaf.factor * shown(maps[17], *corners).unwrap_or([1.0; 4])[3];
                    let share = share.clamp(0.0, 1.0);
                    let texel = shown(maps[18], *corners).unwrap_or([1.0; 4]);
                    let through = std::array::from_fn(|k| leaf.color[k] * texel[k] * share);
                    (1.0 - share, pack_color(through, 0.0) << 8)
                });
                triangles.push(Triangle {
                    a,
                    color: pack_color(color.map(|v| v * kept), there),
                    b,
                    glow: pack_light(std::array::from_fn(|k| glow[k] * light[k])),
                    c,
                    both: u32::from(sheet) | leaf,
                });
                materials.push(part.material as u32);
                let normals = corners.map(|i| {
                    let normal = unpack_direction(vertices.frames[i as usize][0]);
                    unit(bent.map(|row| dot(row, normal)), [0.0; 3])
                });
                let flat = unit(across, [0.0; 3]);
                // What is upside down or bends sharply would only look worse for it.
                let leans = normals.map(|normal| dot(normal, flat));
                let least = leans.into_iter().fold(1.0, f32::min);
                let uvs = maps[0].map_or([[0.0; 2]; 3], |info| lies(&info, *corners));
                let holes = if cut && there < 1.0 {
                    material.alpha_cutoff / factor[3].max(1e-3)
                } else {
                    0.0
                };
                skins.push(Skin {
                    uvs: near_nought(uvs),
                    tile: Skin::named(tile, 0.2 < least && least < 0.9995, holes),
                    normals: normals.map(pack_direction),
                    paint: pack_color(paint.map(|v| v * kept), 0.0),
                });
            }
        }
        Self::with(&limbs, swatches.into())
    }

    /// The triangles with some of the materials. With `sides` they are white and do not glow, so
    /// that whoever places them says what they look like, and whether they have two outsides.
    pub(in super::super) fn only(
        &self,
        which: impl Fn(u32) -> bool,
        sides: Option<Sides>,
    ) -> Option<Self> {
        let mut limbs = Sorted::new();
        let mut swatches: Arc<[Arc<Swatch>]> = Arc::default();
        for Limb {
            shape: piece,
            hangs,
        } in &self.limbs
        {
            swatches = piece.swatches.clone();
            let Heap {
                triangles,
                materials,
                skins,
            } = heap(&mut limbs, *hangs);
            for (at, material) in piece.materials.iter().enumerate() {
                if !which(*material) {
                    continue;
                }
                let triangle = Triangle {
                    both: piece.triangles[at].both & !LAMP,
                    ..piece.triangles[at]
                };
                let white = |sides| Triangle {
                    color: pack_color([1.0; 3], 1.0),
                    glow: 0,
                    both: match sides {
                        Sides::Own => triangle.both,
                        Sides::Front => 0,
                        Sides::Both => 1,
                    },
                    ..triangle
                };
                triangles.push(sides.map_or(triangle, white));
                materials.push(*material);
                if let Some(skin) = piece.skins.get(at) {
                    skins.push(match sides {
                        None => *skin,
                        Some(_) => skin.bare(),
                    });
                }
            }
        }
        Self::with(&limbs, swatches)
    }

    /// What one of its materials looks like on the whole.
    pub(in super::super) fn tone(&self, material: u32) -> Average {
        let tones = self.tones.get_or_init(|| {
            let all = (self.limbs.iter())
                .flat_map(|Limb { shape, .. }| shape.triangles.iter().zip(&shape.materials));
            let count = all.clone().map(|(_, m)| m + 1).max().unwrap_or(0);
            let mut sums = vec![([0.0; 3], [0.0; 3], 0.0); count as usize];
            for (t, material) in all {
                let across = cross(sub(t.b, t.a), sub(t.c, t.a));
                let area = dot(across, across).sqrt();
                let (own, light) = (unpack_color(t.color), unpack_light(t.glow));
                let (color, glow, sum) = &mut sums[*material as usize];
                *color = std::array::from_fn(|k| color[k] + own[k] * area);
                *glow = std::array::from_fn(|k| glow[k] + light[k] * area);
                *sum += area;
            }
            let of = |(color, glow, sum): (Vec3, Vec3, f32)| match sum > 0.0 {
                true => Average {
                    color: color.map(|v| v / sum),
                    glow: glow.map(|v| v / sum),
                    there: 1.0,
                },
                false => Average::default(),
            };
            sums.into_iter().map(of).collect()
        });
        tones.get(material as usize).copied().unwrap_or_default()
    }

    /// All parts of it have the same `swatches`.
    fn with(sorted: &Sorted, swatches: Arc<[Arc<Swatch>]>) -> Option<Self> {
        let mut limbs = Vec::new();
        for (hangs, heap) in sorted {
            let triangles = &heap.triangles;
            let (own, mut lamps) = with_lamps(triangles);
            let spans: Vec<Span> = triangles.iter().map(Triangle::span).collect();
            for list in parted(&spans, MOST) {
                let Some(part) = Shape::of_list(&own, (&heap.materials, &heap.skins), &list) else {
                    continue;
                };
                limbs.push(Limb {
                    shape: Arc::new(Shape {
                        glows: std::mem::take(&mut lamps),
                        swatches: swatches.clone(),
                        ..part
                    }),
                    hangs: *hangs,
                });
            }
        }
        (!limbs.is_empty()).then(|| Self {
            limbs,
            tones: OnceLock::new(),
        })
    }
}

impl Limb {
    /// Where it is on a model with these joints. The second is the same in steps of a few centimetres, so that light
    /// does not have to be found anew all the time while something sways.
    pub(in super::super) fn places(&self, model: &Rows, joints: &[Rows]) -> [Rows; 2] {
        let now = |h: Hangs| Some(after(joints.get(h.joint as usize)?, &h.back));
        let Some(joint) = &self.hangs.and_then(now) else {
            return [*model; 2];
        };
        let [low, high] = self.shape.around;
        let middle: Vec3 = std::array::from_fn(|k| 0.5 * (low[k] + high[k]));
        let round = |v: f32, steps: f32| (v * steps).round() / steps;
        let mut steady = joint.map(|row| row.map(|v| round(v, 64.0)));
        let there = moved(joint, middle);
        for (row, there) in steady.iter_mut().zip(there) {
            row[3] = round(there, 16.0) - dot([row[0], row[1], row[2]], middle);
        }
        [after(model, joint), after(model, &steady)]
    }
}

/// Triangles with the material of each, and what they look like from near if that is known.
#[derive(Default)]
struct Heap {
    triangles: Vec<Triangle>,
    materials: Vec<u32>,
    skins: Vec<Skin>,
}

/// Rows that turn normals as `rows` turn what they stand on.
fn cofactors(rows: &Rows) -> [Vec3; 3] {
    let [x, y, z] = rows.map(|[a, b, c, _]| [a, b, c]);
    let sign = 1.0_f32.copysign(dot(x, cross(y, z)));
    [cross(y, z), cross(z, x), cross(x, y)].map(|row| row.map(|v| v * sign))
}

/// Places in a picture that repeats, moved by whole pictures so that half floats are fine enough for them.
fn near_nought(uvs: [[f32; 2]; 3]) -> [u32; 3] {
    let least = |k: usize| {
        uvs.iter()
            .map(|uv| uv[k])
            .fold(f32::INFINITY, f32::min)
            .floor()
    };
    let first = [least(0), least(1)];
    uvs.map(|uv| {
        let [u, v] = std::array::from_fn(|k| u32::from(half(uv[k] - first[k])));
        u | v << 16
    })
}

/// Heaps of triangles by what moves them.
type Sorted = Vec<(Option<Hangs>, Heap)>;

fn heap(sorted: &mut Sorted, hangs: Option<Hangs>) -> &mut Heap {
    let known = sorted.iter().position(|(other, _)| *other == hangs);
    let at = known.unwrap_or_else(|| {
        sorted.push((hangs, Heap::default()));
        sorted.len() - 1
    });
    &mut sorted[at].1
}

/// The triangles, of which some are marked as [`LAMP`], and those lamps.
fn with_lamps(triangles: &[Triangle]) -> (Vec<Triangle>, Vec<Patch>) {
    let mut own = triangles.to_vec();
    let shining: Vec<usize> = (0..triangles.len())
        .filter(|i| triangles[*i].glow != 0)
        .collect();
    if shining.is_empty() {
        return (own, Vec::new());
    }
    let spots: Vec<Spot> = (shining.iter())
        .map(|i| triangles[*i].spot(unpack_light(triangles[*i].glow)))
        .collect();
    let Panels { all, covered, .. } = glows::patches(&spots, true);
    for (i, _) in shining.iter().zip(covered).filter(|(_, covered)| *covered) {
        own[*i].both |= LAMP;
    }
    (own, all)
}

impl Shape {
    /// Lamps for all of it, each as bright as one, whatever its size.
    pub(in super::super) fn evenly(&self) -> &[Patch] {
        self.evenly.get_or_init(|| {
            let spots: Vec<Spot> = self.triangles.iter().map(|t| t.spot([1.0; 3])).collect();
            glows::patches(&spots, false).all
        })
    }

    /// White, for its materials to colour. The back of a triangle counts as the inside of something.
    pub(in super::super) fn of_mesh(mesh: &Mesh) -> Option<Self> {
        let corners = mesh.indices.as_chunks::<3>().0.iter();
        let triangles: Vec<Triangle> = corners
            .map(|corners| {
                let own = corners.map(|i| &mesh.vertices[i as usize]);
                let color =
                    std::array::from_fn(|k| own.iter().map(|v| v.color[k]).sum::<f32>() / 3.0);
                Triangle {
                    a: own[0].position,
                    color: pack_color(color, 1.0),
                    b: own[1].position,
                    glow: 0,
                    c: own[2].position,
                    both: 0,
                }
            })
            .collect();
        Self::new(&triangles)
    }

    /// Cells of a grid of heights, `corner` and `color` of which say where its points are and what
    /// is there. They are cut as the ground is drawn.
    pub(in super::super) fn of_cells(
        [columns, rows]: [Range<u32>; 2],
        corner: impl Fn(u32, u32) -> Vec3,
        color: impl Fn(Vec3) -> Vec3,
    ) -> Option<Self> {
        let mut triangles = Vec::with_capacity(2 * columns.len() * rows.len());
        for y in rows {
            for x in columns.clone() {
                let [a, b] = [corner(x, y), corner(x + 1, y)];
                let [c, d] = [corner(x, y + 1), corner(x + 1, y + 1)];
                for [a, b, c] in [[a, c, b], [b, c, d]] {
                    let middle = std::array::from_fn(|k| (a[k] + b[k] + c[k]) / 3.0);
                    triangles.push(Triangle {
                        a,
                        color: pack_color(color(middle), 1.0),
                        b,
                        glow: 0,
                        c,
                        both: 0,
                    });
                }
            }
        }
        Self::new(&triangles)
    }

    pub(super) fn new(triangles: &[Triangle]) -> Option<Self> {
        let (own, glows) = with_lamps(triangles);
        let all: Vec<u32> = (0..own.len() as u32).collect();
        let shape = Self::of_list(&own, (&[], &[]), &all)?;
        Some(Self { glows, ..shape })
    }

    /// Those of the triangles that are in the list. `materials` and `skins` have one for each triangle, or none.
    fn of_list(
        triangles: &[Triangle],
        (materials, skins): (&[u32], &[Skin]),
        list: &[u32],
    ) -> Option<Self> {
        let spans: Vec<Span> = (list.iter())
            .map(|i| triangles[*i as usize].span())
            .collect();
        let (quads, order) = grow(&spans, HELD, DEEPEST[0]);
        let of = |i: &u32| list[*i as usize] as usize;
        let materials = order.iter().filter_map(|i| materials.get(of(i)).copied());
        let skins = order.iter().filter_map(|i| skins.get(of(i)).copied());
        (!quads.is_empty()).then(|| Self {
            quads,
            around: around(&spans),
            triangles: order.iter().map(|i| triangles[of(i)]).collect(),
            glows: Vec::new(),
            evenly: OnceLock::new(),
            materials: materials.collect(),
            skins: skins.collect(),
            swatches: Arc::default(),
        })
    }

    /// The box around it where `rows` put it.
    pub(in super::super) fn span(&self, rows: &Rows) -> Span {
        placed(self.around, rows)
    }
}

/// The box around a box where `rows` put it.
pub(super) fn placed([low, high]: Span, rows: &Rows) -> Span {
    let half: Vec3 = std::array::from_fn(|k| 0.5 * (high[k] - low[k]));
    let center = moved(rows, std::array::from_fn(|k| low[k] + half[k]));
    let half = super::super::model::turned_box(rows, half);
    // Flat things have a box all the same.
    let half = half.map(|v| v + 1e-4 + 1e-6 * stretch(rows));
    [
        std::array::from_fn(|k| center[k] - half[k]),
        std::array::from_fn(|k| center[k] + half[k]),
    ]
}

impl Triangle {
    fn spot(&self, light: Vec3) -> Spot {
        Spot {
            corners: [self.a, self.b, self.c],
            light,
            both: self.both & BOTH > 0,
        }
    }

    fn span(&self) -> Span {
        let all = [self.a, self.b, self.c];
        let pick = |pick: fn(f32, f32) -> f32| -> Vec3 {
            std::array::from_fn(|k| pick(pick(all[0][k], all[1][k]), all[2][k]))
        };
        [pick(f32::min), pick(f32::max)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unpack(packed: u32) -> Vec3 {
        let exponent = (packed >> 27) as i32 - 15 - 9;
        let part = |shift: u32| (packed >> shift & 511) as f32 * (exponent as f32).exp2();
        [part(0), part(9), part(18)]
    }

    #[test]
    fn light_keeps_its_colour_over_a_wide_range() {
        assert_eq!(pack_light([0.0; 3]), 0);
        for light in [
            [1.0, 1.0, 1.0],
            [0.01, 0.02, 0.005],
            [300.0, 20.0, 1.0],
            [0.999, 0.5, 0.25],
            [65000.0, 3.0, 0.0],
        ] {
            let back = unpack(pack_light(light));
            let most = light.into_iter().fold(0.0, f32::max);
            for k in 0..3 {
                assert!(
                    (back[k] - light[k]).abs() <= most / 400.0,
                    "{light:?} {back:?}"
                );
            }
        }
    }

    #[test]
    fn a_large_model_is_in_pieces_that_know_what_they_were() {
        // A street of tiles, some of which glow, in two materials.
        let count = 2 * MOST + 6;
        let tile = |i: usize| {
            let x = (i / 40) as f32;
            let z = (i % 40) as f32 * 0.2;
            Triangle {
                a: [x, 0.0, z],
                color: pack_color([0.5, 0.25, 0.125], 1.0),
                b: [x, 0.0, z + 0.2],
                glow: if i.is_multiple_of(4000) {
                    pack_light([8.0; 3])
                } else {
                    0
                },
                c: [x + 0.2, 0.0, z],
                both: 0,
            }
        };
        let triangles: Vec<Triangle> = (0..count).map(tile).collect();
        let materials: Vec<u32> = (0..count).map(|i| (i % 2) as u32).collect();
        let body = {
            let heap = Heap {
                triangles,
                materials,
                skins: Vec::new(),
            };
            Body::with(&vec![(None, heap)], Arc::default()).unwrap()
        };
        let shapes = |body: &Body| -> Vec<Arc<Shape>> {
            body.limbs.iter().map(|limb| limb.shape.clone()).collect()
        };
        let pieces = shapes(&body);
        assert_eq!(pieces.len(), 4);
        let held: usize = pieces.iter().map(|p| p.triangles.len()).sum();
        assert_eq!(held, count);
        for piece in &pieces {
            let [low, high] = piece.around;
            assert!(high[0] - low[0] < 0.3 * (count / 40) as f32);
        }
        let lamps: usize = pieces.iter().map(|p| p.glows.len()).sum();
        assert_eq!(lamps, count.div_ceil(4000));
        // What glows has a lamp and is dark for rays, and is still known to glow.
        let dark = |p: &Arc<Shape>| {
            let mut all = p.triangles.iter();
            all.all(|t| t.glow == 0 || t.both & LAMP != 0)
        };
        assert!(pieces.iter().all(dark));
        assert!(body.tone(0).glow[0] > 0.0 && body.tone(1).glow == [0.0; 3]);
        assert!((body.tone(1).color[0] - 0.5).abs() < 0.01);
        let one = body.only(|material| material == 1, None).unwrap();
        let held: usize = shapes(&one).iter().map(|p| p.triangles.len()).sum();
        assert_eq!(held, count / 2);
        assert!(body.only(|material| material == 7, None).is_none());
    }

    #[test]
    fn what_sways_is_where_its_joint_puts_it() {
        let corner = |x: f32, z: f32| [100.0 + x, 3.0, z];
        let triangle = Triangle {
            a: corner(0.0, 0.0),
            color: 0,
            b: corner(0.0, 1.0),
            glow: 0,
            c: corner(1.0, 0.0),
            both: 0,
        };
        // The file has it a hundred times as large, around where it hangs.
        let hangs = [100.0, 4.0, 0.0];
        let rest: Rows = std::array::from_fn(|r| {
            let mut row = [0.0, 0.0, 0.0, hangs[r]];
            row[r] = 0.01;
            row
        });
        let joint = Hangs {
            joint: 1,
            back: back(&rest).unwrap(),
        };
        let body = {
            let heap = Heap {
                triangles: vec![triangle],
                materials: vec![0],
                skins: Vec::new(),
            };
            Body::with(&vec![(Some(joint), heap)], Arc::default()).unwrap()
        };
        // Turned by three degrees, a hundred metres from the middle of the model.
        let (s, c) = 0.05_f32.sin_cos();
        let turn = [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]];
        let turned: Rows = std::array::from_fn(|r| {
            let [x, y, z] = turn[r].map(|v| v * 0.01);
            [x, y, z, hangs[r]]
        });
        let still = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 7.0],
        ];
        let off = |rows: &Rows, corner: Vec3, right: Vec3| {
            let gap = sub(moved(rows, corner), moved(&still, right));
            dot(gap, gap).sqrt()
        };
        let [exact, steady] = body.limbs[0].places(&still, &[still, turned]);
        for corner in [triangle.a, triangle.b, triangle.c] {
            let arm = sub(corner, hangs);
            let right = std::array::from_fn(|k| dot(turn[k], arm) + hangs[k]);
            let [exact, steady] = [exact, steady].map(|rows| off(&rows, corner, right));
            assert!(exact < 1e-3 && steady < 0.08, "{exact} and {steady}");
        }
        // At rest it is where the file has it.
        for rows in body.limbs[0].places(&still, &[still, rest]) {
            let gap = off(&rows, triangle.a, triangle.a);
            assert!(gap < 0.04, "{gap}");
        }
        // What does not hang on anything is where the model is.
        let fixed = Limb {
            hangs: None,
            shape: body.limbs[0].shape.clone(),
        };
        assert_eq!(fixed.places(&still, &[still, turned]), [still; 2]);
    }

    #[test]
    fn a_small_picture_has_the_colours_of_the_large_one() {
        let (width, height) = (200, 60);
        // White on the left, black on the right, and half of it cut away at the bottom.
        let rgba = (0..width * height).flat_map(|i| {
            let shade = if i % width < width / 2 { 255 } else { 0 };
            let there = if i / width < height / 2 { 255 } else { 0 };
            [shade, shade, shade, there]
        });
        let picture = Picture {
            width,
            height,
            rgba: rgba.collect(),
        };
        let small = Small::new(&picture, linear);
        assert!((small.whole[0] - 0.5).abs() < 0.02 && (small.whole[3] - 0.5).abs() < 0.02);
        let near = |u: f32, v: f32| [[u, v], [u + 0.01, v], [u, v + 0.01]];
        let wrap = [GlbWrap::Repeat; 2];
        assert_eq!(small.within(near(0.2, 0.2), wrap), [1.0; 4]);
        assert_eq!(small.within(near(1.7, -0.2), wrap), [0.0; 4]);
        let clamped = [GlbWrap::Clamp; 2];
        assert_eq!(small.within(near(1.7, -0.2), clamped), [0.0, 0.0, 0.0, 1.0]);
        let all = [[0.0, 0.0], [3.0, 0.0], [0.0, 3.0]];
        assert_eq!(small.within(all, wrap), small.whole);
    }
}
