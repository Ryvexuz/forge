//! What rays of bounced light see of a model or a ground: few triangles, each in one colour.
use super::super::glows::{self, Panels, Patch, Spot};
use super::super::levels::Level;
use super::super::model::{Model, Picture, maps_of, moved, stretch};
use super::super::{Mesh, Rows, Vec3, cross, dot, sub};
use super::tree::{Node, Span, grow};
use bytemuck::{Pod, Zeroable};
use materials::{Average, Sides};
use scene::gltf::{GlbAlphaMode, GlbTextureInfo, GlbWrap};
use std::ops::Range;
use std::sync::OnceLock;

/// How far it may stray from the model: as a part of its radius, and in metres.
const STRAYS: (f32, f32) = (0.02, 0.08);
/// It has no more triangles than this if any version of the model has fewer.
const MOST: usize = 40_000;
/// Triangles in the last boxes of its tree.
const HELD: usize = 4;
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
    /// One when it has two outsides.
    pub both: u32,
}

/// Triangles in a tree, in the space of what they are of.
#[derive(Debug)]
pub(in super::super) struct Shape {
    pub(super) nodes: Vec<Node>,
    pub(super) triangles: Vec<Triangle>,
    /// Lamps for what glows of itself and is small. The triangles themselves are dark then.
    pub(in super::super) glows: Vec<Patch>,
    /// The same if all of it glowed.
    evenly: OnceLock<Vec<Patch>>,
    /// What each triangle gives, with those that have a lamp. Empty when none glows.
    glow: Vec<u32>,
    /// Which material of the model each triangle has. Empty for what is not a model.
    materials: Vec<u32>,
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
struct Small {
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
        let (wide, high) = (picture.width as usize, picture.height as usize);
        let (width, height) = (wide.min(SMALL), high.min(SMALL));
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

impl Shape {
    /// `None` when there is nothing that light could fall on, or when it bends.
    pub(in super::super) fn of_model(
        model: &Model,
        indices: &[u32],
        levels: &[Level],
    ) -> Option<Self> {
        if !model.skin.is_empty() || model.flat {
            return None;
        }
        let most = (STRAYS.0 * model.bounds().1).min(STRAYS.1);
        let count = |level: &Level| {
            let parts = level.parts.iter().map(|(_, count)| *count as usize);
            parts.sum::<usize>() / 3
        };
        let level = (levels.iter().rev().find(|level| level.error <= most))
            .filter(|level| count(level) <= MOST)
            .or_else(|| {
                let many = model.indices.len() / 3 > MOST;
                let fewer = levels.iter().find(|level| count(level) <= MOST);
                fewer.filter(|_| many).or(levels.last().filter(|_| many))
            });

        let mut small: Vec<Option<Small>> = model.images.iter().map(|_| None).collect();
        let (mut triangles, mut materials) = (Vec::new(), Vec::new());
        for (at, part) in model.parts.iter().enumerate() {
            let material = &model.materials[part.material];
            let through = material.transmission.is_some_and(|t| t.factor > 0.5);
            if material.alpha_mode == GlbAlphaMode::Blend || through {
                continue;
            }
            let maps = maps_of(material);
            let shape = &part.geometry;
            let (first, count) = level.map_or((shape.first_index, shape.indices), |l| l.parts[at]);
            let own = &indices[first as usize..(first + count) as usize];
            // Colour, and glow as in `maps_of`.
            for info in [maps[0], maps[4]].into_iter().flatten() {
                if let Some(image) = model.textures[info.index]
                    && let Some(picture) = &model.images[image]
                {
                    small[image].get_or_insert_with(|| Small::new(picture.colors(), linear));
                }
            }
            let shown = |map: Option<GlbTextureInfo>, corners: [u32; 3]| {
                let info = map?;
                let small = small[model.textures[info.index]?].as_ref()?;
                let uvs = corners.map(|i| {
                    let uv = model.looks[i as usize].uv;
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
                });
                Some(small.within(uvs, model.samplers[info.index].wrap))
            };
            let glow = material
                .emissive_factor
                .map(|v| v * material.emissive_strength);
            let cut = material.alpha_mode == GlbAlphaMode::Mask;
            for corners in own.as_chunks::<3>().0 {
                let [a, b, c] =
                    corners.map(|i| moved(&part.transform, model.positions[i as usize]));
                let across = cross(sub(b, a), sub(c, a));
                let area = dot(across, across);
                if area.is_nan() || area <= 0.0 {
                    continue;
                }
                let texel = shown(maps[0], *corners).unwrap_or([1.0; 4]);
                let painted: [Vec3; 3] = corners.map(|i| {
                    let packed = model.looks[i as usize].color.to_le_bytes();
                    std::array::from_fn(|k| (f32::from(packed[k]) / 255.0).powi(2))
                });
                let factor = material.base_color_factor;
                let color: Vec3 = std::array::from_fn(|k| {
                    let paint = (painted[0][k] + painted[1][k] + painted[2][k]) / 3.0;
                    factor[k] * texel[k] * paint
                });
                let light = shown(maps[4], *corners).unwrap_or([1.0; 4]);
                let there = if cut { factor[3] * texel[3] } else { 1.0 };
                triangles.push(Triangle {
                    a,
                    color: pack_color(color, there),
                    b,
                    glow: pack_light(std::array::from_fn(|k| glow[k] * light[k])),
                    c,
                    both: u32::from(material.double_sided),
                });
                materials.push(part.material as u32);
            }
        }
        Self::with(&triangles, &materials)
    }

    /// What a triangle gives, even if it has a lamp for that.
    fn glow_of(&self, triangle: usize) -> u32 {
        self.glow.get(triangle).copied().unwrap_or(0)
    }

    /// Lamps for all of it, each as bright as one, whatever its size.
    pub(in super::super) fn evenly(&self) -> &[Patch] {
        self.evenly.get_or_init(|| {
            let spots: Vec<Spot> = self.triangles.iter().map(|t| t.spot([1.0; 3])).collect();
            glows::patches(&spots, false).all
        })
    }

    /// The triangles with some of the materials. With `sides` they are white and do not glow, so
    /// that whoever places them says what they look like, and whether they have two outsides.
    pub(in super::super) fn only(
        &self,
        which: impl Fn(u32) -> bool,
        sides: Option<Sides>,
    ) -> Option<Self> {
        let all = (0..self.triangles.len()).zip(&self.materials);
        let (triangles, materials): (Vec<Triangle>, Vec<u32>) = all
            .filter(|(_, material)| which(**material))
            .map(|(at, material)| {
                let triangle = Triangle {
                    glow: self.glow_of(at),
                    ..self.triangles[at]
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
                (sides.map_or(triangle, white), *material)
            })
            .unzip();
        Self::with(&triangles, &materials)
    }

    /// What one of its materials looks like on the whole.
    pub(in super::super) fn tone(&self, material: u32) -> Average {
        let tones = self.tones.get_or_init(|| {
            let count = self.materials.iter().max().map_or(0, |most| most + 1);
            let mut sums = vec![([0.0; 3], [0.0; 3], 0.0); count as usize];
            for (at, (t, material)) in self.triangles.iter().zip(&self.materials).enumerate() {
                let across = cross(sub(t.b, t.a), sub(t.c, t.a));
                let area = dot(across, across).sqrt();
                let (own, light) = (unpack_color(t.color), unpack_light(self.glow_of(at)));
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
        Self::with(triangles, &[])
    }

    /// `materials` has one for each triangle, or none.
    fn with(triangles: &[Triangle], materials: &[u32]) -> Option<Self> {
        let spans: Vec<Span> = triangles.iter().map(Triangle::span).collect();
        let (nodes, order) = grow(&spans, HELD);
        if nodes.is_empty() {
            return None;
        }
        let shining: Vec<usize> = (0..triangles.len())
            .filter(|i| triangles[*i].glow != 0)
            .collect();
        let spots: Vec<Spot> = (shining.iter())
            .map(|i| triangles[*i].spot(unpack_light(triangles[*i].glow)))
            .collect();
        let Panels { all, covered, .. } = glows::patches(&spots, true);
        let mut own = triangles.to_vec();
        for (i, _) in shining.iter().zip(covered).filter(|(_, covered)| *covered) {
            own[*i].glow = 0;
        }
        Some(Self {
            nodes,
            triangles: order.iter().map(|i| own[*i as usize]).collect(),
            glow: match shining.is_empty() {
                true => Vec::new(),
                false => order.iter().map(|i| triangles[*i as usize].glow).collect(),
            },
            glows: all,
            evenly: OnceLock::new(),
            materials: (order.iter())
                .filter_map(|i| materials.get(*i as usize).copied())
                .collect(),
            tones: OnceLock::new(),
        })
    }

    /// The box around it where `rows` put it.
    pub(in super::super) fn span(&self, rows: &Rows) -> Span {
        self.span_of(0, rows)
    }

    /// The same for what is in one of its boxes.
    pub(super) fn span_of(&self, node: u32, rows: &Rows) -> Span {
        let Node { low, high, .. } = self.nodes[node as usize];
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
}

impl Triangle {
    fn spot(&self, light: Vec3) -> Spot {
        Spot {
            corners: [self.a, self.b, self.c],
            light,
            both: self.both > 0,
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
