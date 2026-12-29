//! Fits the shadow cascades to the camera.
use super::keep::{Rect, Shift};
use super::{Vec3, cross, dot, unit};

/// Texels along one side of a cascade.
pub(super) const MAP_SIZE: u32 = 2048;
pub(super) const CASCADES: usize = 3;
/// Where each cascade ends, as a share of the shadow distance.
const ENDS: [f32; CASCADES] = [0.10, 0.32, 1.0];
/// What stands still is kept in them. They are this much larger than they have to be, and move in steps
/// of the same size, so most frames find all of it there.
const SLACK: [f32; CASCADES] = [0.03, 0.0625, 0.125];

/// Camera values the renderer works with.
#[derive(Clone, Copy, Debug)]
pub(super) struct View {
    pub eye: Vec3,
    pub right: Vec3,
    pub up: Vec3,
    pub forward: Vec3,
    /// Half the width and height of the view one metre away, or anywhere in a parallel view.
    pub tan: [f32; 2],
    pub near: f32,
    /// Its rays do not meet in the eye.
    pub parallel: bool,
}

/// How far a parallel view shows things before and behind the eye.
pub(super) const PARALLEL_REACH_M: f32 = 10_000.0;

impl View {
    pub(super) fn new(camera: &super::Camera, aspect: f32) -> Self {
        let forward = unit(camera.forward, [0.0, 0.0, -1.0]);
        let level = cross(forward, camera.up);
        // Looking straight along `up` leaves any roll to choose from.
        let right = if dot(level, level) > 1e-8 {
            unit(level, [1.0, 0.0, 0.0])
        } else {
            unit(cross(forward, [0.0, 0.0, 1.0]), [1.0, 0.0, 0.0])
        };
        let tan_y = match camera.parallel {
            Some(height) => 0.5 * height.max(1e-3),
            None => (camera.fov_y.clamp(0.02, 3.0) * 0.5).tan(),
        };
        Self {
            eye: camera.eye,
            right,
            up: cross(right, forward),
            forward,
            tan: [tan_y * aspect, tan_y],
            near: camera.near.max(1e-3),
            parallel: camera.parallel.is_some(),
        }
    }

    /// How far away something looks, by how large it is in the picture. In a parallel view that is
    /// the same everywhere.
    pub(super) fn looks_away(&self, p: Vec3) -> f32 {
        if self.parallel {
            return 2.0 * self.tan[1];
        }
        let away = super::sub(p, self.eye);
        dot(away, away).sqrt()
    }

    pub(super) fn sees(&self, center: Vec3, radius: f32) -> bool {
        let rel = super::sub(center, self.eye);
        let z = dot(rel, self.forward);
        if self.parallel {
            return z.abs() < PARALLEL_REACH_M + radius
                && dot(rel, self.right).abs() < self.tan[0] + radius
                && dot(rel, self.up).abs() < self.tan[1] + radius;
        }
        // Distance outside a side plane, along the normal of that plane.
        let outside = |axis: Vec3, tan: f32| (dot(rel, axis).abs() - z * tan) / tan.hypot(1.0);
        z > -radius
            && outside(self.right, self.tan[0]) < radius
            && outside(self.up, self.tan[1]) < radius
    }

    /// Planes around all it sees. What is further behind one than its radius is not seen.
    pub(super) fn planes(&self) -> [[f32; 4]; 6] {
        let plane = |n: Vec3, off: f32| [n[0], n[1], n[2], off - dot(n, self.eye)];
        let towards = |axis: Vec3, sign: f32, tan: f32| {
            if self.parallel {
                return plane(axis.map(|v| v * sign), tan);
            }
            let long = tan.hypot(1.0);
            let n = std::array::from_fn(|k| (self.forward[k] * tan + axis[k] * sign) / long);
            plane(n, 0.0)
        };
        let ahead = if self.parallel { PARALLEL_REACH_M } else { 0.0 };
        let [x, y] = self.tan;
        [
            towards(self.right, 1.0, x),
            towards(self.right, -1.0, x),
            towards(self.up, 1.0, y),
            towards(self.up, -1.0, y),
            plane(self.forward, ahead),
            NO_PLANE,
        ]
    }
}

/// Nothing is behind it.
const NO_PLANE: [f32; 4] = [0.0, 0.0, 0.0, 1e30];

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Cascade {
    /// World to texture coordinates and depth.
    pub matrix: [f32; 16],
    pub texel: f32,
    axes: [Vec3; 3],
    center: [f32; 2],
    /// How far it goes from the center to its sides.
    reach: [f32; 2],
    /// From the lowest to the highest point along the sun.
    range: [f32; 2],
}

impl Cascade {
    /// The range is from the lowest to the highest point along the sun, and `size` how many texels
    /// the map has along a side.
    fn new(axes: [Vec3; 3], center: [f32; 2], reach: f32, [lo, hi]: [f32; 2], size: u32) -> Self {
        let (lo, hi) = if lo < hi { (lo, hi) } else { (0.0, 1.0) };
        let (lo, hi) = (
            ((lo - 1.0) / 8.0).floor() * 8.0,
            ((hi + 1.0) / 8.0).ceil() * 8.0,
        );
        let mut m = [0.0; 16];
        for k in 0..3 {
            m[k * 4] = axes[0][k] / (2.0 * reach);
            m[k * 4 + 1] = -axes[1][k] / (2.0 * reach);
            m[k * 4 + 2] = -axes[2][k] / (hi - lo);
        }
        m[12] = 0.5 - center[0] / (2.0 * reach);
        m[13] = 0.5 + center[1] / (2.0 * reach);
        m[14] = hi / (hi - lo);
        m[15] = 1.0;
        Self {
            matrix: m,
            texel: 2.0 * reach / size as f32,
            axes,
            center,
            reach: [reach; 2],
            range: [lo, hi],
        }
    }

    /// Towards the sun as it was when this was drawn.
    pub(super) const fn sun(&self) -> Vec3 {
        self.axes[2]
    }

    /// How far from its middle it goes.
    pub(super) const fn reaches(&self) -> f32 {
        self.reach[0]
    }

    /// Whether a sphere can cast a shadow onto anything in this cascade.
    pub(super) fn holds(&self, center: Vec3, radius: f32) -> bool {
        (0..2).all(|k| (dot(center, self.axes[k]) - self.center[k]).abs() < self.reach[k] + radius)
            && dot(center, self.axes[2]) + radius > self.range[0]
    }

    /// The texels that the shadow of a sphere can touch, if it is not all beside the map.
    pub(super) fn texels(&self, center: Vec3, radius: f32, size: u32) -> Option<Rect> {
        if radius < 0.0 {
            return None;
        }
        let at = |k: usize, sign: f32| {
            let off = (dot(center, self.axes[k]) - self.center[k]) * sign;
            let side = |edge: f32| (off + edge + self.reach[k]) / self.texel;
            // One more for how edges are rounded.
            let low = (side(-radius) - 1.0).floor().clamp(0.0, size as f32);
            let high = (side(radius) + 1.0).ceil().clamp(0.0, size as f32);
            [low as u32, high as u32]
        };
        let ([left, right], [top, bottom]) = (at(0, 1.0), at(1, -1.0));
        (left < right && top < bottom).then_some(Rect([left, top, right, bottom]))
    }

    /// The same for the things in some of its texels.
    pub(super) fn part(&self, Rect([left, top, right, bottom]): Rect, size: u32) -> Self {
        let half = |a: u32, b: u32| 0.5 * (b - a) as f32 * self.texel;
        let off = |a: u32, b: u32| (0.5 * (a + b) as f32 - 0.5 * size as f32) * self.texel;
        Self {
            center: [
                self.center[0] + off(left, right),
                self.center[1] - off(top, bottom),
            ],
            reach: [half(left, right), half(top, bottom)],
            ..*self
        }
    }

    /// Where to find what this one holds once the map is that one, if both have texels in common.
    pub(super) fn shift_to(&self, next: &Self, size: u32) -> Option<Shift> {
        if self.axes != next.axes || self.reach != next.reach {
            return None;
        }
        let by = |k: usize| ((next.center[k] - self.center[k]) / self.texel).round();
        let (x, y) = (by(0), -by(1));
        if x.abs().max(y.abs()) >= size as f32 {
            return None;
        }
        let ([low, high], [next_low, next_high]) = (self.range, next.range);
        Some(Shift {
            texels: [x as i32, y as i32],
            scale: (high - low) / (next_high - next_low),
            offset: (next_high - high) / (next_high - next_low),
        })
    }

    /// Planes around all it holds, as [`View::planes`].
    pub(super) fn planes(&self) -> [[f32; 4]; 6] {
        let side = |k: usize, sign: f32| {
            let [x, y, z] = self.axes[k].map(|v| v * sign);
            [x, y, z, self.reach[k] - sign * self.center[k]]
        };
        let [x, y, z] = self.axes[2];
        [
            side(0, 1.0),
            side(0, -1.0),
            side(1, 1.0),
            side(1, -1.0),
            [x, y, z, -self.range[0]],
            NO_PLANE,
        ]
    }
}

/// The view of one shadow map of a local light.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Tile {
    /// World to texture coordinates and depth, before the division.
    pub matrix: [f32; 16],
    /// Metres per texel at one metre.
    pub texel: f32,
    pub eye: Vec3,
    axes: [Vec3; 3],
    tan: f32,
    near: f32,
    range: f32,
}

/// What is nearer to a light than this is not in its shadow maps. What is closer to a lamp than half as much again as
/// what glows is a part of it, such as the bars of a lantern: they hide little of what glows, while a map would take
/// them for walls. A lamp can also say how much around it that is.
pub(super) fn near_of(light: &super::PointLight) -> f32 {
    let glows = if light.panel.is_none() {
        1.5 * light.radius.max(0.01)
    } else {
        0.0
    };
    let far = light.range.max(0.01);
    light.clear.max(glows).clamp(far * 0.01, far * 0.5)
}

impl Tile {
    fn new(light: &super::PointLight, [forward, up]: [Vec3; 2], tan: f32, size: u32) -> Self {
        let right = unit(cross(forward, up), [1.0, 0.0, 0.0]);
        let up = cross(right, forward);
        let far = light.range.max(0.01);
        let near = near_of(light);
        let (a, b) = (far / (far - near), far * near / (far - near));
        let mut m = [0.0; 16];
        for k in 0..3 {
            m[k * 4] = 0.5 * forward[k] + right[k] / (2.0 * tan);
            m[k * 4 + 1] = 0.5 * forward[k] - up[k] / (2.0 * tan);
            m[k * 4 + 2] = a * forward[k];
            m[k * 4 + 3] = forward[k];
        }
        for row in 0..4 {
            m[12 + row] = -(0..3)
                .map(|k| m[k * 4 + row] * light.position[k])
                .sum::<f32>();
        }
        m[14] -= b;
        Self {
            matrix: m,
            texel: 2.0 * tan / size as f32,
            eye: light.position,
            axes: [right, up, forward],
            tan,
            near,
            range: far,
        }
    }

    /// How many maps a light needs: one for each side it shines to.
    pub(super) fn count(light: &super::PointLight) -> usize {
        let narrow = light.cone.is_some_and(|cone| cone.outer < 1.2);
        if light.panel.is_some() || narrow {
            1
        } else {
            6
        }
    }

    /// Those maps, `size` texels wide.
    pub(super) fn all(light: &super::PointLight, size: u32) -> Vec<Self> {
        let upright = |v: Vec3| {
            if v[1].abs() > 0.99 {
                [0.0, 0.0, 1.0]
            } else {
                [0.0, 1.0, 0.0]
            }
        };
        if let Some(panel) = light.panel {
            let forward = unit(cross(panel.across, panel.along), [0.0, -1.0, 0.0]);
            // What it lights at more grazing angles than 72 degrees gets hardly any light.
            return vec![Self::new(light, [forward, upright(forward)], 3.0, size)];
        }
        match light.cone {
            Some(cone) if Self::count(light) == 1 => {
                let forward = unit(cone.direction, [0.0, -1.0, 0.0]);
                let tan = cone.outer.max(0.01).tan() * 1.03;
                vec![Self::new(light, [forward, upright(forward)], tan, size)]
            }
            // A little overlap leaves room for soft edges.
            _ => [0, 1, 2]
                .into_iter()
                .flat_map(|axis| [1.0, -1.0].map(|side| (axis, side)))
                .map(|(axis, side)| {
                    let mut forward = [0.0; 3];
                    forward[axis] = side;
                    Self::new(light, [forward, upright(forward)], 1.03, size)
                })
                .collect(),
        }
    }

    /// Whether a sphere can cast a shadow in this map.
    pub(super) fn holds(&self, center: Vec3, radius: f32) -> bool {
        let rel = super::sub(center, self.eye);
        let [x, y, z] = self.axes.map(|axis| dot(rel, axis));
        let slack = radius * self.tan.hypot(1.0);
        z > -radius
            && dot(rel, rel) < (self.range + radius).powi(2)
            && x.abs() < z * self.tan + slack
            && y.abs() < z * self.tan + slack
    }

    /// The texels that the shadow of a sphere can touch, of `size` across the map.
    pub(super) fn texels(&self, center: Vec3, radius: f32, size: u32) -> Option<Rect> {
        let rel = super::sub(center, self.eye);
        let [x, y, z] = self.axes.map(|axis| dot(rel, axis));
        // What is nearer than this is not in the map, see `new`.
        let (from, to) = ((z - radius).max(self.near), z + radius);
        if to <= from {
            return None;
        }
        let at = |v: f32| {
            let low = v - radius;
            let high = v + radius;
            let low = low / if low < 0.0 { from } else { to };
            let high = high / if high > 0.0 { from } else { to };
            let texel = |v: f32| (0.5 + 0.5 * v / self.tan) * size as f32;
            // One more for how edges are rounded.
            let edge = |v: f32| v.clamp(0.0, size as f32) as u32;
            [
                edge((texel(low) - 1.0).floor()),
                edge((texel(high) + 1.0).ceil()),
            ]
        };
        let ([left, right], [top, bottom]) = (at(x), at(-y));
        (left < right && top < bottom).then_some(Rect([left, top, right, bottom]))
    }
}

/// Lowest and highest point of a set of spheres along the sun.
pub(super) fn depth_range(spheres: impl Iterator<Item = (Vec3, f32)>, sun: Vec3) -> [f32; 2] {
    spheres.fold(
        [f32::INFINITY, f32::NEG_INFINITY],
        |[lo, hi], (center, radius)| {
            let d = dot(center, sun);
            [lo.min(d - radius), hi.max(d + radius)]
        },
    )
}

/// Two directions across the light of the sun, and the one towards it.
fn sun_axes(sun: Vec3) -> [Vec3; 3] {
    let side = if sun[1].abs() > 0.99 {
        [0.0, 0.0, 1.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let right = unit(cross(side, sun), [1.0, 0.0, 0.0]);
    [right, cross(sun, right), sun]
}

/// How far from and to where a parallel view goes through a box, along its way from the eye. A wide
/// floor reaches far to all sides, and only what is in the picture counts.
fn depth_in_view(view: &View, center: Vec3, half: Vec3) -> Option<[f32; 2]> {
    let mut range = None;
    // Every place where the box or the view ends lies on a side of the box.
    for side in 0..6 {
        let (axis, u, v) = (side / 2, (side / 2 + 1) % 3, (side / 2 + 2) % 3);
        let mut shape: Vec<Vec3> = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)]
            .map(|(a, b)| {
                let mut p = center;
                p[axis] += half[axis] * if side % 2 == 0 { -1.0 } else { 1.0 };
                p[u] += half[u] * a;
                p[v] += half[v] * b;
                super::sub(p, view.eye)
            })
            .to_vec();
        for (across, reach) in [(view.right, view.tan[0]), (view.up, view.tan[1])] {
            for sign in [-1.0, 1.0] {
                let inside = |p: Vec3| reach - dot(p, across) * sign;
                let mut kept = Vec::with_capacity(shape.len() + 1);
                for (i, &b) in shape.iter().enumerate() {
                    let a = shape[(i + shape.len() - 1) % shape.len()];
                    let (from, to) = (inside(a), inside(b));
                    if (from < 0.0) != (to < 0.0) {
                        let t = from / (from - to);
                        kept.push(std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t));
                    }
                    if to >= 0.0 {
                        kept.push(b);
                    }
                }
                shape = kept;
            }
        }
        for p in shape {
            let z = dot(p, view.forward);
            let [lo, hi] = range.unwrap_or([z; 2]);
            range = Some([z.min(lo), z.max(hi)]);
        }
    }
    range
}

/// For a parallel view, whose picture is equally fine everywhere: the first map covers all that it
/// shows of the scene, and the others are empty. Each part of the scene comes as a sphere and half
/// the size of a box around its center.
pub(super) fn one_cascade(
    view: &View,
    sun: Vec3,
    parts: &[(Vec3, f32, Vec3)],
    size: u32,
) -> [Cascade; CASCADES] {
    let axes = sun_axes(sun);
    let seen = parts.iter().filter(|(c, r, _)| view.sees(*c, *r));
    let deep = seen.filter_map(|(c, _, half)| depth_in_view(view, *c, *half));
    let deep = deep.reduce(|a, b| [a[0].min(b[0]), a[1].max(b[1])]);
    let deep = deep.unwrap_or([0.0; 2]);
    let mut bounds = [[f32::INFINITY, f32::NEG_INFINITY]; 2];
    for i in 0..8 {
        let side = |bit: usize| if i >> bit & 1 == 0 { -1.0 } else { 1.0 };
        let (x, y) = (side(0) * view.tan[0], side(1) * view.tan[1]);
        let z = deep[i >> 2];
        let corner: Vec3 = std::array::from_fn(|k| {
            view.eye[k] + view.right[k] * x + view.up[k] * y + view.forward[k] * z
        });
        for (bound, axis) in bounds.iter_mut().zip(&axes) {
            let at = dot(corner, *axis);
            *bound = [bound[0].min(at), bound[1].max(at)];
        }
    }
    let half = bounds
        .iter()
        .map(|b| 0.5 * (b[1] - b[0]))
        .fold(0.0, f32::max);
    // In steps, so that shadows keep still while the view moves a little.
    let half = ((half.max(0.01).log2() * 4.0).ceil() / 4.0).exp2();
    let reach = half * (1.0 + 12.0 / size as f32);
    let texel = 2.0 * reach / size as f32;
    let center = bounds.map(|b| (0.5 * (b[0] + b[1]) / texel).round() * texel);
    let inside = parts
        .iter()
        .map(|(c, r, _)| (*c, *r))
        .filter(|(c, r)| (0..2).all(|k| (dot(*c, axes[k]) - center[k]).abs() < reach + r));
    let depths = depth_range(inside, sun);
    let nowhere = Cascade::new(axes, [1e7; 2], 1.0, [0.0, 1.0], size);
    let mut out = [nowhere; CASCADES];
    out[0] = Cascade::new(axes, center, reach, depths, size);
    out
}

/// From how far behind the sun a map has its turn, as a share of half its width. The edge of a shadow is as soft as the
/// sun is wide, and with a slow one off by a 64th of that.
const DUE: f32 = 1.0 / 32.0;
/// How far behind a faster one may leave it, as they have turns one at a time.
const BEHIND: f32 = 1.0 / 8.0;

/// Where the sun was when each map was drawn. While it moves they follow in turns, as to draw all of them again for
/// each picture takes long and shows nothing.
#[derive(Default)]
pub(super) struct Followed {
    drawn: Option<[Vec3; CASCADES]>,
    last: Vec3,
}

impl Followed {
    /// The directions to draw maps for, with a sun of half a width of `size` radians. After a `cut` nothing is kept.
    pub(super) fn follow(&mut self, sun: Vec3, size: f32, cut: bool) -> [Vec3; CASCADES] {
        let rests = std::mem::replace(&mut self.last, sun) == sun;
        let off = |from: Vec3| {
            let d = super::sub(sun, from);
            dot(d, d).sqrt()
        };
        let size = size.max(0.0);
        let mut all = self.drawn.filter(|_| !cut).unwrap_or([sun; CASCADES]);
        let most = (0..CASCADES).max_by(|a, b| off(all[*a]).total_cmp(&off(all[*b])));
        for (i, from) in all.iter_mut().enumerate() {
            // One at a time before it is too late, and once the sun rests as well.
            let turn = Some(i) == most && (rests || off(*from) > DUE * size);
            if turn || off(*from) > BEHIND * size {
                *from = sun;
            }
        }
        self.drawn = Some(all);
        all
    }
}

/// `suns` are the directions of the sun for each map, with how far what is in it reaches along that: for all but the
/// last map the whole scene, and for that what never moves. Each map is `size` texels wide.
pub(super) fn cascades(
    view: &View,
    suns: [(Vec3, [f32; 2]); CASCADES],
    distance: f32,
    size: u32,
) -> [Cascade; CASCADES] {
    let distance = distance.max(1.0);
    std::array::from_fn(|i| {
        let (sun, depths) = suns[i];
        let axes = sun_axes(sun);
        let start = if i == 0 {
            view.near
        } else {
            ENDS[i - 1] * distance
        };
        let end = ENDS[i] * distance;
        // The smallest sphere around this slice of the view. A sphere keeps its size while the
        // camera turns, so the size of a texel never changes.
        let k2 = view.tan[0] * view.tan[0] + view.tan[1] * view.tan[1];
        let ahead = (0.5 * (start + end) * (1.0 + k2)).min(end);
        let radius = ((end - ahead).powi(2) + end * end * k2).sqrt();
        let radius = (radius * 16.0).ceil() / 16.0 * (1.0 + SLACK[i]);
        // Room for the filter at the border.
        let reach = radius * (1.0 + 12.0 / size as f32);
        let texel = 2.0 * reach / size as f32;
        let step = texel * (0.5 * SLACK[i] * size as f32).floor().max(1.0);
        // Whole steps keep every caster on the same samples as the camera travels.
        let middle: Vec3 = std::array::from_fn(|k| view.eye[k] + view.forward[k] * ahead);
        let center = [0, 1].map(|k| (dot(middle, axes[k]) / step).round() * step);

        Cascade::new(axes, center, reach, depths, size)
    })
}

#[cfg(test)]
mod tests {
    use super::super::Camera;
    use super::*;

    fn project(c: &Cascade, p: Vec3) -> Vec3 {
        std::array::from_fn(|r| {
            (0..3).map(|k| c.matrix[k * 4 + r] * p[k]).sum::<f32>() + c.matrix[12 + r]
        })
    }

    #[test]
    fn every_cascade_covers_its_slice_and_moves_by_whole_texels() {
        let sun = unit([0.45, 0.85, 0.30], [0.0; 3]);
        let range = [-20.0, 60.0];
        let mut before: Option<[Cascade; CASCADES]> = None;
        for step in 0..60 {
            let t = step as f32 * 0.137;
            let camera = Camera::look_at(
                [t * 3.0, 4.0, -t],
                [t.sin() * 20.0, 1.0, t.cos() * 20.0],
                1.05,
            );
            let view = View::new(&camera, 16.0 / 9.0);
            let now = cascades(&view, [(sun, range); CASCADES], 100.0, MAP_SIZE);
            for (i, c) in now.iter().enumerate() {
                let start = if i == 0 {
                    view.near
                } else {
                    ENDS[i - 1] * 100.0
                };
                for z in [start, ENDS[i] * 100.0] {
                    for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                        let p = std::array::from_fn(|k| {
                            view.eye[k]
                                + z * (view.forward[k]
                                    + sx * view.tan[0] * view.right[k]
                                    + sy * view.tan[1] * view.up[k])
                        });
                        let [u, v, _] = project(c, p);
                        assert!(
                            (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v),
                            "{i}: {u} {v}"
                        );
                    }
                }
            }
            if let Some(before) = before {
                for (a, b) in before.iter().zip(&now) {
                    assert_eq!(a.texel, b.texel);
                    for k in 0..2 {
                        let moved = (a.matrix[12 + k] - b.matrix[12 + k]) * MAP_SIZE as f32;
                        assert!((moved - moved.round()).abs() < 0.02, "{moved}");
                    }
                }
            }
            before = Some(now);
        }
    }

    #[test]
    fn maps_follow_the_sun_in_turns() {
        let size = 0.0047;
        let at = |turn: f32| [turn.cos(), turn.sin(), 0.0];
        let off = |a: Vec3, b: Vec3| dot(super::super::sub(a, b), super::super::sub(a, b)).sqrt();
        let mut followed = Followed::default();
        let mut before = followed.follow(at(0.5), size, false);
        assert_eq!(before, [at(0.5); CASCADES]);
        let mut drawn = 0;
        let mut turn = 0.5;
        for _ in 0..120 {
            // As fast as if a day took a quarter of an hour, at 60 pictures a second.
            turn += std::f32::consts::TAU / (900.0 * 60.0);
            let now = followed.follow(at(turn), size, false);
            assert!(now.iter().all(|sun| off(*sun, at(turn)) <= BEHIND * size));
            let new = now.iter().zip(&before).filter(|(a, b)| a != b).count();
            assert!(new <= 1, "{new} at once");
            drawn += new;
            before = now;
        }
        assert!((30..=120).contains(&drawn), "{drawn} of 360");
        // Once it rests all of them get there, and stay.
        for _ in 0..CASCADES {
            before = followed.follow(at(turn), size, false);
        }
        assert_eq!(before, [at(turn); CASCADES]);
        // They are there at once after it has jumped, and after a cut.
        assert_eq!(followed.follow(at(0.6), size, false), [at(0.6); CASCADES]);
        assert_eq!(
            followed.follow(at(0.60001), size, true),
            [at(0.60001); CASCADES]
        );
    }

    #[test]
    fn one_cascade_covers_all_that_a_parallel_view_shows() {
        let sun = unit([0.45, 0.35, 0.30], [0.0; 3]);
        let camera = Camera::orthographic([3.0, 9.0, 2.0], [0.0, 0.0, -1.0], [0.0, 1.0, 0.0], 30.0);
        let view = View::new(&camera, 1.5);
        // The last one is out of view and casts a shadow into it.
        let spheres = [
            ([0.0, 5.0, -50.0], 4.0),
            ([10.0, 0.0, 20.0], 2.0),
            ([25.0 + 18.0, 9.0 + 20.0, -50.0 + 12.0], 1.0),
        ];
        let parts = spheres.map(|(center, radius)| (center, radius, [radius; 3]));
        let [all, rest @ ..] = one_cascade(&view, sun, &parts, MAP_SIZE);
        for (center, radius) in spheres {
            assert!(all.holds(center, radius));
            assert!(rest.iter().all(|c| !c.holds(center, radius)));
        }
        for (center, radius) in &spheres[..2] {
            for k in 0..3 {
                let mut p = *center;
                p[k] += radius;
                let at = project(&all, p);
                assert!(at.iter().all(|v| (0.0..=1.0).contains(v)), "{at:?}");
            }
        }
        // Fine enough for the size of the view.
        assert!(all.texel < 0.12, "{}", all.texel);

        // A floor of a kilometre does not make them coarse, from above or at an angle.
        let floor = [([0.0; 3], 710.0, [500.0, 0.1, 500.0])];
        for forward in [[0.0, -1.0, 0.0], unit([0.3, -0.8, -0.5], [0.0; 3])] {
            let camera = Camera::orthographic([3.0, 9.0, 2.0], forward, [0.0, 0.0, -1.0], 4.0);
            let [all, ..] = one_cascade(&View::new(&camera, 1.5), sun, &floor, MAP_SIZE);
            assert!(all.texel < 0.012, "{}", all.texel);
        }
        let camera = Camera::orthographic([0.0, 9.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, -1.0], 4.0);
        let deep = depth_in_view(&View::new(&camera, 1.5), [0.0; 3], [500.0, 0.1, 500.0]);
        let [near, far] = deep.unwrap();
        assert!((near - 8.9).abs() < 1e-4 && (far - 9.1).abs() < 1e-4);
    }

    #[test]
    fn depth_grows_away_from_the_sun() {
        let sun = [0.0, 1.0, 0.0];
        let view = View::new(&Camera::look_at([0.0, 5.0, 10.0], [0.0; 3], 1.0), 1.0);
        for c in cascades(&view, [(sun, [0.0, 30.0]); CASCADES], 50.0, MAP_SIZE) {
            let [high, low] = [30.0, 0.0].map(|y| project(&c, [0.0, y, 0.0])[2]);
            assert!(high >= 0.0 && high < low && low <= 1.0, "{high} {low}");
        }
    }
}
