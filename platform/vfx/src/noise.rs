//! Turbulent air: a flow that repeats in every direction and never gathers or thins out.
//!
//! The flow is a sum of waves, each of which blows across the way it travels. That makes its
//! divergence zero, so smoke swirls without clumping.

use std::sync::OnceLock;

use foundation::vec::Vec3;

use crate::random::three;

/// Points along each side of the grid.
pub const SIDE: usize = 32;
/// Swirls along each side of the box after which the flow repeats.
const SWIRLS: f32 = 4.0;
const WAVES: u32 = 40;

fn grid() -> &'static [[f32; 4]] {
    static GRID: OnceLock<Vec<[f32; 4]>> = OnceLock::new();
    GRID.get_or_init(|| {
        let mut waves = Vec::new();
        let mut n = 0;
        while waves.len() < WAVES as usize {
            let [a, b, c] = three(0x5eed, n, 0);
            let [phase, u, v] = three(0x5eed, n, 1);
            n += 1;
            // Whole numbers of waves fit into the box, so its sides meet.
            let way = [a, b, c].map(|v| (v * 13.0).floor() - 6.0);
            let length = (way[0] * way[0] + way[1] * way[1] + way[2] * way[2]).sqrt();
            if !(2.0..=6.0).contains(&length) {
                continue;
            }
            let way = Vec3::new(way[0], way[1], way[2]);
            let (side, other) = (way * (1.0 / length)).orthonormal_perp_pair(0.9);
            let turn = std::f32::consts::TAU * u;
            // Larger swirls are stronger, as in real air.
            let strength = (0.5 + v) * length.powf(-5.0 / 6.0);
            let blows = (side * turn.cos() + other * turn.sin()) * strength;
            waves.push((
                way * std::f32::consts::TAU,
                phase * std::f32::consts::TAU,
                blows,
            ));
        }
        let mut grid = Vec::with_capacity(SIDE * SIDE * SIDE);
        for z in 0..SIDE {
            for y in 0..SIDE {
                for x in 0..SIDE {
                    let at = Vec3::new(x as f32, y as f32, z as f32) * (1.0 / SIDE as f32);
                    let mut flow = Vec3::ZERO;
                    for &(way, phase, blows) in &waves {
                        flow += blows * (way.dot(at) + phase).sin();
                    }
                    grid.push([flow.x, flow.y, flow.z, 0.0]);
                }
            }
        }
        let mean = grid
            .iter()
            .map(|v| v.iter().map(|v| v * v).sum::<f32>())
            .sum::<f32>()
            / grid.len() as f32;
        let scale = mean.sqrt().recip();
        for v in grid.iter_mut().flatten() {
            *v *= scale;
        }
        grid
    })
}

/// A prepared flow, so that the inner loop does not ask whether the grid exists.
#[derive(Clone, Copy)]
pub struct Flow(&'static [[f32; 4]; SIDE * SIDE * SIDE]);

impl Flow {
    pub fn get() -> Self {
        Self(grid().try_into().expect("the grid has this size"))
    }

    /// The flow at a place, in units of its usual strength. Swirls are about one unit wide.
    #[inline]
    pub fn at(self, x: f32, y: f32, z: f32) -> [f32; 3] {
        const SCALE: f32 = SIDE as f32 / SWIRLS;
        const MASK: usize = SIDE - 1;
        let split = |v: f32| {
            let v = v * SCALE;
            let whole = v.floor();
            // Only the lowest bits count, so wrapping around is right.
            ((whole as i64 as usize) & MASK, v - whole)
        };
        let ((x0, fx), (y0, fy), (z0, fz)) = (split(x), split(y), split(z));
        let (x1, y1, z1) = ((x0 + 1) & MASK, (y0 + 1) & MASK, (z0 + 1) & MASK);
        let point = |x: usize, y: usize, z: usize| {
            self.0[((z * SIDE + y) * SIDE + x) & (SIDE * SIDE * SIDE - 1)]
        };
        let mix = |a: [f32; 4], b: [f32; 4], t: f32| {
            let mut r = [0.0; 4];
            for i in 0..4 {
                r[i] = a[i] + (b[i] - a[i]) * t;
            }
            r
        };
        let near = mix(
            mix(point(x0, y0, z0), point(x1, y0, z0), fx),
            mix(point(x0, y1, z0), point(x1, y1, z0), fx),
            fy,
        );
        let far = mix(
            mix(point(x0, y0, z1), point(x1, y0, z1), fx),
            mix(point(x0, y1, z1), point(x1, y1, z1), fx),
            fy,
        );
        let [x, y, z, _] = mix(near, far, fz);
        [x, y, z]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flow_repeats_without_seams_and_does_not_gather() {
        let flow = Flow::get();
        let there = |x: f32, y: f32, z: f32| flow.at(x, y, z);
        let near =
            |a: [f32; 3], b: [f32; 3], by: f32| a.iter().zip(b).all(|(a, b)| (a - b).abs() < by);
        assert!(near(there(0.3, -1.2, 2.0), there(4.3, 2.8, -2.0), 1e-3));
        assert!(near(there(-1e-4, 0.5, 0.5), there(1e-4, 0.5, 0.5), 1e-2));
        // Differences over one cell of the grid, compared with how much the flow changes at all.
        let h = 4.0 / SIDE as f32;
        let (mut gathers, mut changes) = (0.0, 0.0);
        for n in 0..2000 {
            let [x, y, z] = three(1, n, 0).map(|v| (v * SIDE as f32).floor() * h);
            let dx = (there(x + h, y, z)[0] - there(x - h, y, z)[0]) / (2.0 * h);
            let dy = (there(x, y + h, z)[1] - there(x, y - h, z)[1]) / (2.0 * h);
            let dz = (there(x, y, z + h)[2] - there(x, y, z - h)[2]) / (2.0 * h);
            gathers += (dx + dy + dz).powi(2);
            changes += dx * dx + dy * dy + dz * dz;
        }
        assert!(gathers < changes * 0.05, "{gathers} of {changes}");
    }
}
