//! Local lights: which of them reach each part of the view, and the shadow maps that they keep.
use super::keep::{Rect, gathered};
use super::light::{MAP_SIZE, Tile, View, near_of};
use super::{Cone, Panel, PointLight, Vec3, dot, sub, unit};
use bytemuck::{Pod, Zeroable};
use std::cmp::Reverse;

/// Lights beyond this many are left out, farthest from the camera first. Only those that can reach
/// something in the picture count.
pub const MAX_LIGHTS: usize = 512;

/// The view is divided into so many cells across, up and in depth. light.wgsl knows them too.
pub(super) const CELLS: [u32; 3] = [16, 9, 16];
pub(super) const CELL_COUNT: usize = (CELLS[0] * CELLS[1] * CELLS[2]) as usize;
/// Each cell has one bit for every light.
pub(super) const CELL_BYTES: u64 = (CELL_COUNT * MAX_LIGHTS.div_ceil(32) * 4) as u64;

/// A sphere around all that a light reaches.
pub(super) fn reach(light: &PointLight) -> (Vec3, f32) {
    let range = light.range;
    let ahead = |cone: Cone, way: f32| {
        let axis = unit(cone.direction, [0.0, -1.0, 0.0]);
        std::array::from_fn(|k| light.position[k] + axis[k] * way)
    };
    match light.cone.filter(|_| light.panel.is_none()) {
        Some(cone) if cone.outer < std::f32::consts::FRAC_PI_4 => {
            let half = 0.5 * range / cone.outer.max(0.0).cos();
            (ahead(cone, half), half)
        }
        Some(cone) if cone.outer < std::f32::consts::FRAC_PI_2 => {
            let (sin, cos) = cone.outer.sin_cos();
            (ahead(cone, range * cos), range * sin)
        }
        _ => (light.position, range),
    }
}

/// For each cell of the view the lights that may reach it.
pub(super) struct Cells {
    /// Factor and offset from the logarithm of the distance to the place in depth, how many words
    /// each cell has, and the first light that only counts at what is nearby.
    pub rule: [f32; 4],
    pub bits: Vec<u32>,
}

impl Cells {
    /// `lights` are spheres. Of those from `glowing` on the light is found for one pixel in four.
    pub(super) fn new(view: &View, lights: &[(Vec3, f32)], glowing: usize) -> Self {
        let words = lights.len().div_ceil(32);
        let mut bits = vec![0; CELL_COUNT * words];
        let [steep, offset] = spread(view, CELLS, lights, |cell, i| {
            bits[cell * words + i / 32] |= 1 << (i % 32);
        });
        Self {
            rule: [steep, offset, words as f32, glowing as f32],
            bits,
        }
    }
}

/// Finds the cells of a view divided like that which spheres may reach, one sphere after the other. Returns the
/// factor and offset that lead the shader from a distance to a slice.
pub(super) fn spread(
    view: &View,
    [columns, rows, slices]: [u32; 3],
    spheres: &[(Vec3, f32)],
    mut found: impl FnMut(usize, usize),
) -> [f32; 2] {
    let local: Vec<_> = spheres
        .iter()
        .map(|(center, radius)| {
            let rel = sub(*center, view.eye);
            let at = [view.right, view.up, view.forward].map(|axis| dot(rel, axis));
            // A little more, because the shader rounds in other places.
            (at, radius * 1.01 + 0.01)
        })
        .collect();
    // The first slice ends one metre away and the last one behind all of them.
    let far = local.iter().map(|([.., z], r)| z + r).fold(2.0, f32::max);
    let steep = (slices - 1) as f32 / far.log2();
    let rule = if view.parallel {
        [0.0, 0.5]
    } else {
        [steep, 1.0]
    };
    let start = |slice: u32| match slice {
        0 => 0.0,
        _ => ((slice - 1) as f32 / steep).exp2(),
    };
    for (i, ([x, y, z], radius)) in local.into_iter().enumerate() {
        for slice in 0..slices {
            let [from, to] = if view.parallel {
                [1.0; 2]
            } else {
                [
                    start(slice).max(z - radius).max(view.near),
                    start(slice + 1).min(z + radius),
                ]
            };
            if from > to || view.parallel && slice > 0 {
                continue;
            }
            // How wide the sphere is at most between the two.
            let off = if view.parallel {
                0.0
            } else {
                z.clamp(from, to) - z
            };
            let wide = (radius * radius - off * off).max(0.0).sqrt();
            let span = |at: f32, tan: f32, count: u32| {
                let (low, high) = (at - wide, at + wide);
                let low = low / if low < 0.0 { from } else { to } / tan;
                let high = high / if high > 0.0 { from } else { to } / tan;
                let cell = |v: f32| ((v * 0.5 + 0.5) * count as f32).floor();
                let last = (count - 1) as f32;
                let empty = low > 1.0 || high < -1.0;
                let (low, high) = (cell(low).clamp(0.0, last), cell(high).clamp(0.0, last));
                (!empty).then_some(low as u32..=high as u32)
            };
            let (Some(across), Some(up)) =
                (span(x, view.tan[0], columns), span(y, view.tan[1], rows))
            else {
                continue;
            };
            // How far the light is from the box around a cell, along one axis.
            let gap = |at: f32, tan: f32, count: u32, i: u32| {
                let edge = |i: u32| (i as f32 / count as f32 * 2.0 - 1.0) * tan;
                let (low, high) = (edge(i), edge(i + 1));
                let low = low * if low < 0.0 { to } else { from };
                let high = high * if high > 0.0 { to } else { from };
                at - at.clamp(low, high)
            };
            for row in up {
                let above = gap(y, view.tan[1], rows, row);
                let left = wide * wide - above * above;
                for column in across.clone() {
                    let aside = gap(x, view.tan[0], columns, column);
                    if aside * aside > left {
                        continue;
                    }
                    let cell = (slice * rows + row) * columns + column;
                    found(cell as usize, i);
                }
            }
        }
    }
    rule
}

/// As in light.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub(super) struct PackedLight([[f32; 4]; 6]);

impl PackedLight {
    /// It is a panel or has shadow maps, as in light.wgsl.
    pub(super) fn special(&self) -> bool {
        self.0[3][1] >= 0.0 || self.0[4][3] > 0.5
    }

    /// How much light it gives.
    pub(super) fn bright(&self) -> f32 {
        let [r, g, b, _] = self.0[1];
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    /// The same thing glows there, with its shadow in the same channel.
    pub(super) fn is(&self, other: &Self) -> bool {
        let what = |PackedLight([position, _, _, size, across, along]): &Self| {
            let [x, y, z, _] = *position;
            ([x, y, z, size[0]], *across, along[0])
        };
        what(self) == what(other)
    }

    /// Its shadow is in this channel of what nearby.wgsl finds. Only for what is round.
    pub(super) fn through(mut self, channel: usize) -> Self {
        self.0[5][0] = channel as f32 + 1.0;
        self
    }

    /// Something that can be seen glows there, which mirrors show.
    pub(super) fn seen(mut self) -> Self {
        self.0[5][3] = -self.0[5][3];
        self
    }
}

/// As in light.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub(super) struct PackedTile {
    matrix: [f32; 16],
    /// Corner and side in the texture, and the layer.
    place: [f32; 4],
}

/// A light, with the first of its shadow maps and the metres of a texel at one metre.
pub(super) fn pack(l: &PointLight, shadow: Option<(usize, f32)>) -> PackedLight {
    let with = |[x, y, z]: Vec3, w: f32| [x, y, z, w];
    let (first, texel) = shadow.map_or((-1.0, 0.0), |(first, texel)| (first as f32, texel));
    // Without a cone the bound is out of reach, so every direction is inside.
    let (axis, outer, slope) = l.cone.map_or(([0.0; 3], -2.0, 1.0), |c| {
        let (inner, outer) = (c.inner.cos(), c.outer.cos());
        let axis = unit(c.direction, [0.0, -1.0, 0.0]);
        (axis, outer, 1.0 / (inner - outer).max(1e-3))
    });
    let around = f32::from(u8::from(Tile::count(l) > 1));
    let size = |radius: f32| [radius.max(0.01), first, around, texel];
    let mut out = [
        with(l.position, l.range),
        with(l.color, outer),
        with(axis, slope),
        size(l.radius),
        [0.0; 4],
        [0.0, 0.0, 0.0, near_of(l)],
    ];
    if let Some(Panel { across, along }) = l.panel {
        let face = super::cross(across, along);
        let area = 4.0 * dot(face, face).sqrt();
        out[2] = with(unit(face, [0.0, -1.0, 0.0]), 1.0);
        // The disc of the same area.
        out[3] = size((area / std::f32::consts::PI).sqrt());
        out[4] = with(across, 1.0);
        out[5] = with(along, near_of(l));
    }
    PackedLight(out)
}

/// Layers of the shadow texture that lights share.
pub(super) const LAMP_LAYERS: usize = 4;
/// Sides of a map in texels. Each is half the next.
pub(super) const SIZES: [u32; 3] = [256, 512, 1024];
/// Maps of the smallest size along a side of a layer. Their square is the bits of a mask.
const UNITS: u32 = MAP_SIZE / SIZES[0];
/// How many maps there can be.
pub(super) const MAX_TILES: usize = LAMP_LAYERS * (UNITS * UNITS) as usize;

/// Texels along a side of its maps that make the shadows of a light about as fine as the picture.
/// `pixel` is the size of one at one metre.
pub(super) fn wanted_size(light: &PointLight, view: &View, pixel: f32) -> f32 {
    // Most of the light falls on what is this near.
    let near = 0.4 * light.range;
    let gap = sub(light.position, view.eye);
    let away = if view.parallel {
        1.0
    } else {
        (dot(gap, gap).sqrt() - near).max(near)
    };
    2.0 * near / (1.5 * pixel * away).max(1e-6)
}

/// A square of a layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Place {
    pub layer: u32,
    /// Texels.
    pub x: u32,
    pub y: u32,
    pub size: u32,
}

impl Place {
    fn mask(self) -> u64 {
        let [x, y, n] = [self.x, self.y, self.size].map(|v| v / SIZES[0]);
        let row = ((1u64 << n) - 1) << x;
        (0..n).fold(0, |mask, i| mask | row << ((y + i) * UNITS))
    }
}

/// What the maps of a light depend on, besides what is in them.
#[derive(Clone, Copy, PartialEq)]
struct Source {
    position: Vec3,
    range: f32,
    radius: f32,
    cone: Option<Cone>,
    panel: Option<Panel>,
    clear: f32,
}

impl Source {
    const fn of(light: &PointLight) -> Self {
        Self {
            position: light.position,
            range: light.range,
            radius: light.radius,
            cone: light.cone,
            panel: light.panel,
            clear: light.clear,
        }
    }
}

/// Something that throws a shadow into a map, or a part of that: a name that changes when it does, and where it is. What
/// is everywhere has no end.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Shading {
    /// Of all that is drawn together. It changes when any part of it does.
    pub thing: u64,
    pub name: u64,
    pub ball: (Vec3, f32),
}

/// A map to draw again.
pub(super) struct Renewed {
    /// Which light in the list, and which of its maps.
    pub light: usize,
    pub map: usize,
    /// The texels to draw.
    pub parts: Vec<Rect>,
    /// What has only to be copied, if there is a copy.
    pub still: Option<Still>,
}

/// The copy of a map with only what stands still in it, at the same place of another texture.
pub(super) struct Still {
    /// What is in it, in order.
    names: Vec<u64>,
    /// It has to be drawn first.
    pub is_new: bool,
}

impl Still {
    pub(super) fn has(&self, name: u64) -> bool {
        self.names.binary_search(&name).is_ok()
    }
}

/// A map that changes twice within so many frames gets a copy of what stands still. Something moves in it then, and
/// most of what it shows does not.
const SOON: u64 = 8;

/// One shadow map.
pub(super) struct Map {
    pub place: Place,
    pub view: Tile,
    /// What was drawn in it, once something was, by name, and in which frame.
    holds: Option<Vec<Shading>>,
    drawn: u64,
    /// What the copy has in it, see [`Still`]. Nothing if there is none.
    still: Vec<u64>,
    /// Frames since something else should have been in it.
    late: u32,
}

/// The shadow maps of one light.
struct Kept {
    source: Source,
    size: u32,
    maps: Vec<Map>,
    /// The frame that last needed them.
    used: u64,
    /// Not needed in the frame before, so its maps may show what was long ago.
    back: bool,
}

/// Shadow maps that stay from frame to frame, for as long as there is room.
#[derive(Default)]
pub(super) struct LampShadows {
    kept: Vec<Kept>,
    masks: [u64; LAMP_LAYERS],
    frame: u64,
}

impl LampShadows {
    /// Everything has to be drawn again.
    pub(super) fn forget(&mut self) {
        for map in self.kept.iter_mut().flat_map(|k| &mut k.maps) {
            map.holds = None;
            map.still.clear();
        }
    }

    /// Finds room for the maps of these lights, the most important first, each with the size it
    /// would like. The answer for each says which ones it has got. Those that throw the same shadows
    /// share their maps, and take room once.
    pub(super) fn assign(
        &mut self,
        lights: &[(&PointLight, f32)],
        largest: u32,
    ) -> Vec<Option<usize>> {
        let mut own: Vec<(&PointLight, f32)> = Vec::new();
        let same: Vec<usize> = (lights.iter())
            .map(|&(light, wanted)| {
                let source = Source::of(light);
                let known = own.iter().position(|(l, _)| Source::of(l) == source);
                known.unwrap_or_else(|| {
                    own.push((light, wanted));
                    own.len() - 1
                })
            })
            .collect();
        let got = self.assign_each(&own, largest);
        same.into_iter().map(|i| got[i]).collect()
    }

    fn assign_each(&mut self, lights: &[(&PointLight, f32)], largest: u32) -> Vec<Option<usize>> {
        self.frame += 1;
        let mut sizes: Vec<u32> = lights
            .iter()
            .map(|(light, wanted)| {
                let wanted = wanted.clamp(SIZES[0] as f32, largest as f32);
                let has = self.find(light).map(|i| self.kept[i].size);
                // Sizes should not change back and forth while the camera moves a little.
                let good = |size: &u32| {
                    (0.7 * wanted..2.8 * wanted).contains(&(*size as f32)) && *size <= largest
                };
                has.filter(good)
                    .unwrap_or_else(|| (wanted.ceil() as u32).next_power_of_two())
            })
            .collect();
        shrink_to_fit(&mut sizes, |i| Tile::count(lights[i].0) as u32);

        let mut out = vec![None; lights.len()];
        let mut missing = Vec::new();
        for (i, ((light, _), &size)) in lights.iter().zip(&sizes).enumerate() {
            if size == 0 {
                continue;
            }
            match self.find(light) {
                Some(k) if self.kept[k].size == size => {
                    let kept = &mut self.kept[k];
                    if kept.used < self.frame {
                        kept.back = kept.used + 1 < self.frame;
                    }
                    kept.used = self.frame;
                    out[i] = Some(k);
                }
                _ => missing.push(i),
            }
        }
        if missing.is_empty() {
            return out;
        }
        missing.sort_by_key(|&i| (Reverse(sizes[i]), i));
        if !missing.iter().all(|&i| self.add(lights[i].0, sizes[i])) {
            // There is enough room, but in pieces that are too small.
            self.kept.clear();
            self.masks = Default::default();
            let mut all: Vec<usize> = (0..sizes.len()).filter(|&i| sizes[i] > 0).collect();
            all.sort_by_key(|&i| (Reverse(sizes[i]), i));
            for i in all {
                self.add(lights[i].0, sizes[i]);
            }
        }
        // Places in the list have changed.
        let find = |light| self.find(light);
        lights
            .iter()
            .zip(&sizes)
            .map(|((light, _), size)| (*size > 0).then(|| find(light)).flatten())
            .collect()
    }

    fn find(&self, light: &PointLight) -> Option<usize> {
        let source = Source::of(light);
        self.kept.iter().position(|k| k.source == source)
    }

    /// Makes maps for a light, in place of those it had and if need be of some that this frame has
    /// no use for.
    fn add(&mut self, light: &PointLight, size: u32) -> bool {
        if let Some(old) = self.find(light) {
            self.free(old);
        }
        let mut maps = Vec::new();
        for view in Tile::all(light, size) {
            let place = loop {
                if let Some(place) = self.room(size) {
                    break place;
                }
                let unused = (0..self.kept.len()).filter(|&i| self.kept[i].used < self.frame);
                let Some(oldest) = unused.min_by_key(|&i| self.kept[i].used) else {
                    for Map { place, .. } in maps {
                        self.masks[place.layer as usize] &= !place.mask();
                    }
                    return false;
                };
                self.free(oldest);
            };
            self.masks[place.layer as usize] |= place.mask();
            maps.push(Map {
                place,
                view,
                holds: None,
                drawn: 0,
                still: Vec::new(),
                late: 0,
            });
        }
        self.kept.push(Kept {
            source: Source::of(light),
            size,
            maps,
            used: self.frame,
            back: false,
        });
        true
    }

    fn free(&mut self, at: usize) {
        for map in self.kept.swap_remove(at).maps {
            self.masks[map.place.layer as usize] &= !map.place.mask();
        }
    }

    /// A free square, where it breaks up as little of the other room as possible.
    fn room(&self, size: u32) -> Option<Place> {
        let around = |place: Place, side: u32| {
            let around = Place {
                x: place.x / side * side,
                y: place.y / side * side,
                size: side,
                ..place
            };
            (self.masks[place.layer as usize] & around.mask()).count_ones()
        };
        let across = MAP_SIZE / size;
        (0..LAMP_LAYERS as u32 * across * across)
            .map(|i| Place {
                layer: i / (across * across),
                x: i % across * size,
                y: i / across % across * size,
                size,
            })
            .filter(|p| self.masks[p.layer as usize] & p.mask() == 0)
            .max_by_key(|p| {
                let [small, large] = [SIZES[1], SIZES[2]].map(|side| around(*p, side.max(size)));
                let used = self.masks[p.layer as usize].count_ones();
                (small, large, used, Reverse((p.layer, p.y, p.x)))
            })
    }

    pub(super) fn maps(&self, light: usize) -> &[Map] {
        &self.kept[light].maps
    }

    /// Whether a layer has nothing in it that a frame could still read, apart from these maps if all of them
    /// is drawn.
    pub(super) fn only_holds(&self, layer: u32, these: &[Renewed]) -> bool {
        let whole = |k: usize, m: usize| Rect::all(self.kept[k].maps[m].place.size);
        let drawn = |k: usize, m: usize| {
            (these.iter()).any(|r| (r.light, r.map) == (k, m) && r.parts == [whole(k, m)])
        };
        let maps = (0..).zip(&self.kept).flat_map(|(k, kept)| {
            let maps = (0..).zip(&kept.maps);
            maps.map(move |(m, map)| (k, m, map))
        });
        let mut others = maps.filter(|(k, m, map)| map.place.layer == layer && !drawn(*k, *m));
        others.all(|(.., map)| map.holds.is_none())
    }

    /// Picks the maps to draw again, given what should be in each of them. Those of new lights always are, and
    /// up to `most` others, which then show the past for a few frames. Of one that has something in it only
    /// the texels around what has changed are drawn.
    pub(super) fn refresh(
        &mut self,
        mut wanted: Vec<((usize, usize), Vec<Shading>)>,
        most: usize,
    ) -> Vec<Renewed> {
        let mut now = Vec::new();
        let mut later = Vec::new();
        for (order, ((k, m), shading)) in wanted.iter_mut().enumerate() {
            shading.sort_by_key(|s| s.name);
            let kept = &mut self.kept[*k];
            let map = &mut kept.maps[*m];
            if map.holds.as_ref() == Some(shading) {
                map.late = 0;
            } else if map.holds.is_none() || kept.back {
                now.push(order);
            } else {
                map.late += 1;
                later.push((Reverse(map.late), order));
            }
        }
        later.sort_unstable();
        now.extend(later.into_iter().take(most).map(|(_, order)| order));
        now.sort_unstable();
        now.dedup();
        now.into_iter()
            .map(|order| {
                let ((k, m), shading) = &mut wanted[order];
                let map = &mut self.kept[*k].maps[*m];
                map.late = 0;
                let shading = std::mem::take(shading);
                let parts = map.changed(&shading);
                let still = map.stay(&shading, self.frame);
                map.holds = Some(shading);
                map.drawn = self.frame;
                Renewed {
                    light: *k,
                    map: *m,
                    parts,
                    still,
                }
            })
            .collect()
    }
}

impl Map {
    /// What of all this, which is sorted by name, the copy has or gets.
    fn stay(&mut self, now: &[Shading], frame: u64) -> Option<Still> {
        let mut things: Vec<u64> = now.iter().map(|s| s.thing).collect();
        things.sort_unstable();
        let is_there = |thing: &u64| things.binary_search(thing).is_ok();
        let is_new = self.still.is_empty() || !self.still.iter().all(is_there);
        if is_new {
            self.still.clear();
            let before = self.holds.iter().flatten().map(|s| s.thing);
            if self.drawn + SOON >= frame {
                self.still.extend(before.filter(is_there));
                self.still.sort_unstable();
                self.still.dedup();
            }
        }
        let names = self.still.clone();
        (!names.is_empty()).then_some(Still { names, is_new })
    }

    /// The texels in which it would look different with these in it, which are sorted by name.
    fn changed(&self, now: &[Shading]) -> Vec<Rect> {
        let size = self.place.size;
        let Some(before) = &self.holds else {
            return vec![Rect::all(size)];
        };
        let mut out = Vec::new();
        let mut add = |s: &Shading| {
            let (center, radius) = s.ball;
            let part = if radius.is_finite() {
                self.view.texels(center, radius, size)
            } else {
                Some(Rect::all(size))
            };
            out.extend(part);
        };
        let (mut a, mut b) = (before.iter().peekable(), now.iter().peekable());
        loop {
            match (a.peek(), b.peek()) {
                (Some(x), Some(y)) if x == y => {
                    a.next();
                    b.next();
                }
                (Some(x), Some(y)) if x.name == y.name => {
                    add(x);
                    add(y);
                    a.next();
                    b.next();
                }
                (Some(x), y) if y.is_none_or(|y| x.name < y.name) => {
                    add(x);
                    a.next();
                }
                (_, Some(y)) => {
                    add(y);
                    b.next();
                }
                _ => break,
            }
        }
        gathered(&out, size)
    }

    pub(super) fn packed(&self) -> PackedTile {
        let Place { layer, x, y, size } = self.place;
        let [x, y, size] = [x, y, size].map(|v| v as f32 / MAP_SIZE as f32);
        PackedTile {
            matrix: self.view.matrix,
            place: [x, y, size, layer as f32],
        }
    }
}

/// Halves the largest maps of the least important lights until all of them have room. With the
/// smallest size everywhere the last ones go without, and get a zero.
fn shrink_to_fit(sizes: &mut [u32], count: impl Fn(usize) -> u32) {
    let units = |size: u32| (size / SIZES[0]).pow(2);
    let mut total: u32 = (0..sizes.len()).map(|i| units(sizes[i]) * count(i)).sum();
    for large in SIZES.into_iter().rev() {
        for i in (0..sizes.len())
            .rev()
            .filter(|&i| sizes[i] >= large)
            .collect::<Vec<_>>()
        {
            if total <= MAX_TILES as u32 {
                return;
            }
            let less = if large == SIZES[0] { 0 } else { large / 2 };
            total -= (units(sizes[i]) - units(less)) * count(i);
            sizes[i] = less;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::Camera;
    use super::*;

    fn lamp(x: f32) -> PointLight {
        PointLight {
            position: [x, 2.0, 0.0],
            shadow: true,
            ..PointLight::default()
        }
    }

    /// Places that spread over a box without a pattern.
    fn scattered(i: u32, half: f32) -> Vec3 {
        [0.754_877_7, 0.569_840_3, 0.438_579_3]
            .map(|step: f32| ((i as f32 * step).fract() * 2.0 - 1.0) * half)
    }

    #[test]
    fn every_place_in_view_finds_the_lights_that_reach_it() {
        let cone = |outer| Cone {
            direction: [0.3, -1.0, 0.2],
            inner: 0.1,
            outer,
        };
        let lights: Vec<PointLight> = (0..90)
            .map(|i| PointLight {
                position: scattered(i, 25.0),
                range: 1.0 + (i % 13) as f32,
                cone: [None, Some(cone(0.4)), Some(cone(1.2)), Some(cone(2.0))][i as usize % 4],
                ..PointLight::default()
            })
            .collect();
        let spheres: Vec<_> = lights.iter().map(reach).collect();
        let up = [0.0, 1.0, 0.0];
        for camera in [
            Camera::look_at([30.0, 5.0, 18.0], [0.0; 3], 1.0),
            Camera::look_at([0.0, 2.0, 0.0], [4.0, 1.0, 1.0], 1.4),
            Camera::orthographic([0.0, 9.0, 40.0], [0.1, -0.2, -1.0], up, 30.0),
        ] {
            let view = View::new(&camera, 16.0 / 9.0);
            let cells = Cells::new(&view, &spheres, spheres.len());
            let words = cells.rule[2] as usize;
            assert_eq!(words, 3);
            let (mut listed, mut lit, mut places) = (0, 0, 0);
            for i in 0..20_000 {
                let place = scattered(i, 30.0);
                if !view.sees(place, 0.0) {
                    continue;
                }
                places += 1;
                // As light.wgsl finds the cell.
                let rel = sub(place, view.eye);
                let z = dot(rel, view.forward);
                let w = if view.parallel { 1.0 } else { z.max(1e-4) };
                let cell = |axis: Vec3, tan: f32, count: u32| {
                    let at = (dot(rel, axis) / (tan * w) * 0.5 + 0.5) * count as f32;
                    at.clamp(0.0, (count - 1) as f32) as usize
                };
                let deep = w.log2() * cells.rule[0] + cells.rule[1];
                let deep = deep.clamp(0.0, (CELLS[2] - 1) as f32) as usize;
                let column = cell(view.right, view.tan[0], CELLS[0]);
                let row = cell(view.up, view.tan[1], CELLS[1]);
                let first = ((deep * CELLS[1] as usize + row) * CELLS[0] as usize + column) * words;
                for (l, light) in lights.iter().enumerate() {
                    let ray = sub(place, light.position);
                    let away = dot(ray, ray).sqrt();
                    let inside = light.cone.is_none_or(|c| {
                        let axis = unit(c.direction, up);
                        dot(ray, axis) >= away * c.outer.cos()
                    });
                    let has = cells.bits[first + l / 32] >> (l % 32) & 1 == 1;
                    let reached = away < light.range && inside;
                    assert!(has || !reached, "light {l} at {place:?}");
                    listed += u32::from(has);
                    lit += u32::from(reached);
                }
            }
            // Cells are no use if they hold many lights that are elsewhere. A parallel view has no
            // slices in depth.
            let most = if view.parallel { 12 } else { 7 };
            assert!(
                lit > 1000 && listed < most * lit,
                "{listed} for {lit} at {places}"
            );
        }
    }

    #[test]
    fn maps_never_overlap_and_shrink_to_make_room() {
        let mut shadows = LampShadows::default();
        for round in 0..60 {
            let count = [3, 12, 40, 70, 5][round % 5];
            let lights: Vec<_> = (0..count).map(|i| lamp((i + round * 3) as f32)).collect();
            let wanted: Vec<_> = lights
                .iter()
                .enumerate()
                .map(|(i, l)| (l, 1500.0 / (1 + (i + round) % 7) as f32))
                .collect();
            let got = shadows.assign(&wanted, 1024);
            let with = got.iter().flatten().count();
            // 256 maps for six sides.
            assert_eq!(with, count.min(42), "{count} lights");
            let mut taken = [0u64; LAMP_LAYERS];
            for map in got.iter().flatten().flat_map(|k| shadows.maps(*k)) {
                let mask = map.place.mask();
                assert_eq!(mask.count_ones(), (map.place.size / 256).pow(2));
                assert_eq!(taken[map.place.layer as usize] & mask, 0);
                taken[map.place.layer as usize] |= mask;
            }
            let all = shadows.kept.iter().flat_map(|k| &k.maps);
            let used: u32 = all.map(|m| m.place.mask().count_ones()).sum();
            assert_eq!(
                used,
                shadows.masks.iter().map(|m| m.count_ones()).sum::<u32>()
            );
        }
    }

    #[test]
    fn lights_with_the_same_shadows_keep_the_same_maps() {
        // So many that some get smaller maps than they would like, and each is there twice, as something that
        // glows is while it changes from one list to the other.
        let lights: Vec<_> = (0..20).map(|i| lamp(i as f32)).collect();
        let paler: Vec<_> = (lights.iter())
            .map(|l| PointLight {
                color: l.color.map(|c| 0.5 * c),
                ..*l
            })
            .collect();
        let wanted: Vec<_> = (lights.iter().chain(&paler)).map(|l| (l, 500.0)).collect();
        let mut shadows = LampShadows::default();
        let first = shadows.assign(&wanted, 1024);
        assert!(first.iter().all(Option::is_some));
        assert_eq!(first[..20], first[20..]);
        let places = |shadows: &LampShadows| -> Vec<Place> {
            let maps = (0..20).flat_map(|k| shadows.maps(k));
            maps.map(|m| m.place).collect()
        };
        let before = places(&shadows);
        assert_eq!(shadows.assign(&wanted, 1024), first);
        assert_eq!(places(&shadows), before);
    }

    #[test]
    fn a_map_is_drawn_again_only_when_something_in_it_changes() {
        let mut shadows = LampShadows::default();
        let lights = [lamp(0.0), lamp(20.0)];
        let mut frame = |lights: &[&PointLight], moved: u64, most: usize| {
            let wanted: Vec<_> = lights.iter().map(|l| (*l, 300.0)).collect();
            let got = shadows.assign(&wanted, 1024);
            let maps = got
                .iter()
                .flatten()
                .flat_map(|&k| (0..6).map(move |m| (k, m)));
            // Something moves on one side of each light.
            let ball = ([0.0; 3], 1.0);
            let named = |name| {
                vec![Shading {
                    thing: name,
                    name,
                    ball,
                }]
            };
            let wanted: Vec<_> = maps
                .map(|at| (at, named(if at.1 == 2 { moved } else { 7 })))
                .collect();
            shadows.refresh(wanted, most).len()
        };
        let [a, b] = [&lights[0], &lights[1]];
        assert_eq!(frame(&[a, b], 0, 9), 12);
        assert_eq!(frame(&[a, b], 0, 9), 0);
        assert_eq!(frame(&[b, a], 1, 9), 2);
        // With room for one in each frame they take turns.
        assert_eq!(
            [
                frame(&[a, b], 2, 1),
                frame(&[a, b], 2, 1),
                frame(&[a, b], 2, 1)
            ],
            [1, 1, 0]
        );
        // One that comes back into view is brought up to date at once.
        assert_eq!(frame(&[a], 2, 0), 0);
        assert_eq!(frame(&[a, b], 3, 0), 1);
        // One that moves is another light.
        assert_eq!(frame(&[a, &lamp(21.0)], 3, 9), 7);
    }

    #[test]
    fn only_the_texels_around_what_changes_are_drawn_again() {
        let light = lamp(0.0);
        let mut shadows = LampShadows::default();
        let mut frame = |things: &[(u64, Vec3)]| {
            let own = shadows.assign(&[(&light, 1000.0)], 1024)[0].unwrap();
            let shading = |tile: &Tile| -> Vec<Shading> {
                let balls = things.iter().map(|&(name, at)| Shading {
                    thing: name,
                    name,
                    ball: (at, 0.5),
                });
                balls.filter(|s| tile.holds(s.ball.0, s.ball.1)).collect()
            };
            let maps = shadows.maps(own).iter().enumerate();
            let wanted = maps
                .map(|(m, map)| ((own, m), shading(&map.view)))
                .collect();
            shadows.refresh(wanted, 9)
        };
        let [near, far] = [[5.0, 0.0, 0.0], [5.0, 0.0, 3.0]];
        let all = frame(&[(1, near), (2, far)]);
        assert!(all.len() == 6 && all.iter().all(|r| r.parts == [Rect::all(1024)]));
        assert!(frame(&[(2, far), (1, near)]).is_empty());
        // One goes a little to the side: where it was and where it is now.
        let moved = frame(&[(3, [5.0, 0.0, 0.5]), (2, far)]);
        assert!(
            moved.len() == 1 && moved[0].map == 0,
            "only one side sees it"
        );
        let Rect([left, top, right, bottom]) = moved[0].parts[0];
        let (wide, high) = (right - left, bottom - top);
        assert!(
            (100..240).contains(&high) && (150..340).contains(&wide),
            "{wide} {high}"
        );
        // Every point of both is in there.
        for k in 0..1000 {
            let [a, b] = [k as f32 * 0.7, k as f32 * 1.3];
            let way = [a.cos() * b.cos(), b.sin(), a.sin() * b.cos()];
            let z = [0.0, 0.5][k % 2];
            let at = [5.0 + 0.5 * way[0], 0.5 * way[1], z + 0.5 * way[2]];
            let m = Tile::all(&light, 1024)[0].matrix;
            let row = |r: usize| (0..3).map(|c| m[c * 4 + r] * at[c]).sum::<f32>() + m[12 + r];
            let [u, v] = [row(0), row(1)].map(|v| v / row(3) * 1024.0);
            assert!(u > left as f32 && u < right as f32, "{u} {left} {right}");
            assert!(v > top as f32 && v < bottom as f32, "{v} {top} {bottom}");
        }
        // What goes away leaves its place empty.
        assert_eq!(frame(&[(2, far)]).len(), 1);
        assert!(frame(&[(2, far)]).is_empty());
    }
}
