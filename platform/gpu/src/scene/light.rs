//! Fits the shadow cascades to the camera.
use super::{Vec3, cross, dot, unit};

/// Texels along one side of a cascade.
pub(super) const MAP_SIZE: u32 = 2048;
pub(super) const CASCADES: usize = 3;
/// Where each cascade ends, as a share of the shadow distance.
const ENDS: [f32; CASCADES] = [0.10, 0.32, 1.0];
/// The last cascade holds only what never moves. It is this much larger than it has to be, and
/// moves in steps of the same size, so most frames can keep it.
const SLACK: f32 = 0.125;

/// Camera values the renderer works with.
#[derive(Clone, Copy, Debug)]
pub(super) struct View {
    pub eye: Vec3,
    pub right: Vec3,
    pub up: Vec3,
    pub forward: Vec3,
    /// Tangents of the half angles.
    pub tan: [f32; 2],
    pub near: f32,
}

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
        let tan_y = (camera.fov_y.clamp(0.02, 3.0) * 0.5).tan();
        Self {
            eye: camera.eye,
            right,
            up: cross(right, forward),
            forward,
            tan: [tan_y * aspect, tan_y],
            near: camera.near.max(1e-3),
        }
    }

    pub(super) fn sees(&self, center: Vec3, radius: f32) -> bool {
        let rel = super::sub(center, self.eye);
        let z = dot(rel, self.forward);
        // Distance outside a side plane, along the normal of that plane.
        let outside = |axis: Vec3, tan: f32| (dot(rel, axis).abs() - z * tan) / tan.hypot(1.0);
        z > -radius
            && outside(self.right, self.tan[0]) < radius
            && outside(self.up, self.tan[1]) < radius
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Cascade {
    /// World to texture coordinates and depth.
    pub matrix: [f32; 16],
    pub texel: f32,
    axes: [Vec3; 3],
    center: [f32; 2],
    reach: f32,
    floor: f32,
}

impl Cascade {
    /// Whether a sphere can cast a shadow onto anything in this cascade.
    pub(super) fn holds(&self, center: Vec3, radius: f32) -> bool {
        (0..2).all(|k| (dot(center, self.axes[k]) - self.center[k]).abs() < self.reach + radius)
            && dot(center, self.axes[2]) + radius > self.floor
    }
}

/// How many shadow maps local lights share.
pub const MAX_LAMP_TILES: usize = 8;
/// Four of them make one layer of the shadow texture.
pub(super) const LAMP_LAYERS: usize = MAX_LAMP_TILES / 4;

/// The view of one shadow map of a local light.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Tile {
    /// World to texture coordinates and depth, before the division.
    pub matrix: [f32; 16],
    /// Metres per texel at one metre.
    pub texel: f32,
    eye: Vec3,
    axes: [Vec3; 3],
    tan: f32,
    range: f32,
}

impl Tile {
    fn new(light: &super::PointLight, forward: Vec3, up: Vec3, tan: f32) -> Self {
        let right = unit(cross(forward, up), [1.0, 0.0, 0.0]);
        let up = cross(right, forward);
        let far = light.range.max(0.01);
        // light.wgsl knows this one too.
        let near = far * 0.01;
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
            texel: 2.0 * tan / (MAP_SIZE / 2) as f32,
            eye: light.position,
            axes: [right, up, forward],
            tan,
            range: far,
        }
    }

    /// The maps that a light needs: one for each side it shines to.
    pub(super) fn all(light: &super::PointLight) -> Vec<Self> {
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
            return vec![Self::new(light, forward, upright(forward), 3.0)];
        }
        match light.cone {
            Some(cone) if cone.outer < 1.2 => {
                let forward = unit(cone.direction, [0.0, -1.0, 0.0]);
                let tan = cone.outer.max(0.01).tan() * 1.03;
                vec![Self::new(light, forward, upright(forward), tan)]
            }
            // A little overlap leaves room for soft edges.
            _ => [0, 1, 2]
                .into_iter()
                .flat_map(|axis| [1.0, -1.0].map(|side| (axis, side)))
                .map(|(axis, side)| {
                    let mut forward = [0.0; 3];
                    forward[axis] = side;
                    Self::new(light, forward, upright(forward), 1.03)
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

/// `still` and `all` are depth ranges of what never moves and of the whole scene.
pub(super) fn cascades(
    view: &View,
    sun: Vec3,
    distance: f32,
    still: [f32; 2],
    all: [f32; 2],
) -> [Cascade; CASCADES] {
    let side = if sun[1].abs() > 0.99 {
        [0.0, 0.0, 1.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let right = unit(cross(side, sun), [1.0, 0.0, 0.0]);
    let axes = [right, cross(sun, right), sun];
    let distance = distance.max(1.0);
    std::array::from_fn(|i| {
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
        let last = i == CASCADES - 1;
        let radius = (radius * 16.0).ceil() / 16.0 * if last { 1.0 + SLACK } else { 1.0 };
        // Room for the filter at the border.
        let reach = radius * (1.0 + 12.0 / MAP_SIZE as f32);
        let texel = 2.0 * reach / MAP_SIZE as f32;
        let step = if last {
            texel * (0.5 * SLACK * MAP_SIZE as f32).floor()
        } else {
            texel
        };
        // Whole steps keep every caster on the same samples as the camera travels.
        let middle: Vec3 = std::array::from_fn(|k| view.eye[k] + view.forward[k] * ahead);
        let center = [0, 1].map(|k| (dot(middle, axes[k]) / step).round() * step);

        let [lo, hi] = if last { still } else { all };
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
        Cascade {
            matrix: m,
            texel,
            axes,
            center,
            reach,
            floor: lo,
        }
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
            let now = cascades(&view, sun, 100.0, range, range);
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
    fn depth_grows_away_from_the_sun() {
        let sun = [0.0, 1.0, 0.0];
        let view = View::new(&Camera::look_at([0.0, 5.0, 10.0], [0.0; 3], 1.0), 1.0);
        for c in cascades(&view, sun, 50.0, [0.0, 30.0], [0.0, 30.0]) {
            let [high, low] = [30.0, 0.0].map(|y| project(&c, [0.0, y, 0.0])[2]);
            assert!(high >= 0.0 && high < low && low <= 1.0, "{high} {low}");
        }
    }
}
