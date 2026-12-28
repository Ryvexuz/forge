//! Draws the walkable surfaces, the links and the ways of the walkers over a finished picture, as
//! the level editor shows them over its view. It is drawn over everything, walls too.

use std::collections::HashMap;

use foundation::vec::Vec3;

use super::picture::View;
use super::walk::NavDrawing;

/// The colour of each area type: ordinary ground first, the others in turn after it.
pub const NAV_AREA_COLORS: [[u8; 3]; 7] = [
    [60, 150, 255],
    [255, 170, 40],
    [170, 100, 255],
    [90, 210, 110],
    [255, 110, 180],
    [240, 225, 70],
    [50, 215, 215],
];
/// The way of a walker.
const WAY: [u8; 3] = [255, 245, 90];
/// A link that is not in use.
const UNUSED: [u8; 3] = [235, 70, 60];

/// The colour of an area type.
pub fn nav_area_color(area: u8) -> [u8; 3] {
    match area {
        0 => NAV_AREA_COLORS[0],
        more => NAV_AREA_COLORS[1 + usize::from(more - 1) % (NAV_AREA_COLORS.len() - 1)],
    }
}

struct Canvas<'a> {
    rgba: &'a mut [u8],
    width: usize,
    height: usize,
}

impl Canvas<'_> {
    fn blend(&mut self, x: i64, y: i64, color: [u8; 3], share: f32) {
        if x < 0 || y < 0 || x >= self.width as i64 || y >= self.height as i64 {
            return;
        }
        let at = (y as usize * self.width + x as usize) * 4;
        for (old, new) in self.rgba[at..at + 3].iter_mut().zip(color) {
            *old = (f32::from(*old) + (f32::from(new) - f32::from(*old)) * share).round() as u8;
        }
    }

    /// Writes `value` into `mask` for the pixels inside a convex outline.
    fn cover(&self, mask: &mut [u8], corners: &[[f32; 2]], value: u8) {
        let low = |axis: usize| corners.iter().map(|c| c[axis]).fold(f32::MAX, f32::min);
        let high = |axis: usize| corners.iter().map(|c| c[axis]).fold(f32::MIN, f32::max);
        let top = low(1).floor().max(0.0) as usize;
        let bottom = (high(1).ceil().max(0.0) as usize).min(self.height);
        for y in top..bottom {
            // Where the outline crosses the middle of this row.
            let row = y as f32 + 0.5;
            let (mut from, mut to) = (f32::MAX, f32::MIN);
            for i in 0..corners.len() {
                let (a, b) = (corners[i], corners[(i + 1) % corners.len()]);
                if (a[1] <= row) != (b[1] <= row) {
                    let x = a[0] + (row - a[1]) / (b[1] - a[1]) * (b[0] - a[0]);
                    (from, to) = (from.min(x), to.max(x));
                }
            }
            if from < to {
                let from = (from - 0.5).ceil().max(0.0) as usize;
                let to = ((to - 0.5).ceil().max(0.0) as usize).min(self.width);
                if from < to {
                    mask[y * self.width + from..y * self.width + to].fill(value);
                }
            }
        }
    }

    /// A line `thick` pixels wide.
    fn line(&mut self, a: [f32; 2], b: [f32; 2], thick: f32, color: [u8; 3]) {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let length = dx.hypot(dy);
        // Far outside the picture there is nothing to draw and much to walk over.
        let reach = 4.0 * (self.width + self.height) as f32;
        if !length.is_finite() || length > reach {
            return;
        }
        let half = 0.5 * thick;
        let left = (a[0].min(b[0]) - half).floor().max(0.0) as i64;
        let right = (a[0].max(b[0]) + half).ceil().min(self.width as f32) as i64;
        let top = (a[1].min(b[1]) - half).floor().max(0.0) as i64;
        let bottom = (a[1].max(b[1]) + half).ceil().min(self.height as f32) as i64;
        for y in top..bottom {
            for x in left..right {
                let (px, py) = (x as f32 + 0.5 - a[0], y as f32 + 0.5 - a[1]);
                let t = ((px * dx + py * dy) / (length * length).max(1.0e-6)).clamp(0.0, 1.0);
                let away = (px - t * dx).hypot(py - t * dy);
                let share = (half + 0.5 - away).clamp(0.0, 1.0);
                if share > 0.0 {
                    self.blend(x, y, color, share);
                }
            }
        }
    }
}

/// Where the view shows points of the world.
struct Lens {
    view: View,
    size: [f32; 2],
}

impl Lens {
    /// The corners of the part of an outline in front of the camera, in pixels.
    fn outline(&self, corners: &[Vec3]) -> Vec<[f32; 2]> {
        let forward = self.view.forward.normalize();
        // A little past the near plane, so that what lies on it can be shown.
        let near = self.view.near * 1.01;
        let depth = |at: Vec3| (at - self.view.eye).dot(forward) - near;
        let mut shown = Vec::with_capacity(corners.len() + 1);
        for i in 0..corners.len() {
            let (a, b) = (corners[i], corners[(i + 1) % corners.len()]);
            let (da, db) = (depth(a), depth(b));
            if da > 0.0 {
                shown.extend(self.point(a));
            }
            if (da > 0.0) != (db > 0.0) {
                // Just in front of the plane, never behind it by rounding.
                let t = da / (da - db);
                let t = if da > 0.0 {
                    t * 0.999
                } else {
                    t + (1.0 - t) * 0.001
                };
                shown.extend(self.point(a.lerp(b, t)));
            }
        }
        shown
    }

    fn point(&self, at: Vec3) -> Option<[f32; 2]> {
        let [x, y] = self.view.project(at, self.size[0] / self.size[1])?;
        Some([x * self.size[0], y * self.size[1]])
    }

    fn segment(&self, a: Vec3, b: Vec3) -> Option<[[f32; 2]; 2]> {
        match self.outline(&[a, b])[..] {
            [first, .., last] => Some([first, last]),
            _ => None,
        }
    }
}

/// The edges of the triangles that only one of them has: the outline of each area.
fn outlines(drawing: &NavDrawing) -> Vec<(Vec3, Vec3, u8)> {
    let key = |at: Vec3| at.to_array().map(f32::to_bits);
    let mut edges = HashMap::new();
    for (index, (corners, area)) in drawing.triangles.iter().enumerate() {
        for i in 0..3 {
            let (a, b) = (corners[i], corners[(i + 1) % 3]);
            let (low, high) = (key(a).min(key(b)), key(a).max(key(b)));
            let edge = edges
                .entry((low, high, *area))
                .or_insert((0, index * 3 + i, a, b, *area));
            edge.0 += 1;
        }
    }
    let mut once: Vec<_> = edges.into_values().filter(|edge| edge.0 == 1).collect();
    // In the order of the triangles, so that the same level gives the same picture.
    once.sort_unstable_by_key(|edge| edge.1);
    once.into_iter()
        .map(|(_, _, a, b, area)| (a, b, area))
        .collect()
}

/// Draws `drawing` over `rgba`, a picture of `width` by `height` taken from `view`.
pub(super) fn draw(rgba: &mut [u8], width: u32, height: u32, view: View, drawing: &NavDrawing) {
    let (width, height) = (width as usize, height as usize);
    if rgba.len() != width * height * 4 {
        return;
    }
    let lens = Lens {
        view,
        size: [width as f32, height as f32],
    };
    let mut canvas = Canvas {
        rgba,
        width,
        height,
    };
    // The area type of each pixel first, so that every pixel is tinted once.
    let mut mask = vec![0u8; width * height];
    for (corners, area) in &drawing.triangles {
        let shown = lens.outline(corners);
        if shown.len() > 2 {
            canvas.cover(&mut mask, &shown, area.saturating_add(1));
        }
    }
    for (at, &value) in mask.iter().enumerate() {
        if value > 0 {
            let (x, y) = ((at % width) as i64, (at / width) as i64);
            canvas.blend(x, y, nav_area_color(value - 1), 0.35);
        }
    }
    let thin = (height as f32 / 540.0).max(1.0);
    for (a, b, area) in outlines(drawing) {
        if let Some([a, b]) = lens.segment(a, b) {
            canvas.line(a, b, thin, nav_area_color(area));
        }
    }
    for &(start, end, used) in &drawing.links {
        let color = if used { NAV_AREA_COLORS[0] } else { UNUSED };
        // An arch, as a link is not walked along the ground.
        let top = start.lerp(end, 0.5) + Vec3::Y * (0.25 * start.distance(end));
        let arch = |t: f32| start.lerp(top, t).lerp(top.lerp(end, t), t);
        for i in 0..16u8 {
            let at = |i: u8| arch(f32::from(i) / 16.0);
            if let Some([a, b]) = lens.segment(at(i), at(i + 1)) {
                canvas.line(a, b, 2.0 * thin, color);
            }
        }
    }
    for (_, way) in &drawing.paths {
        // Lifted a little, to show over the outlines.
        let lifted: Vec<Vec3> = way.iter().map(|&at| at + Vec3::Y * 0.05).collect();
        for pair in lifted.windows(2) {
            if let Some([a, b]) = lens.segment(pair[0], pair[1]) {
                canvas.line(a, b, 3.0 * thin, WAY);
            }
        }
        // Where it goes.
        if let Some(&end) = lifted.last()
            && let Some(at) = lens.outline(&[end]).first()
        {
            canvas.line(*at, *at, 10.0 * thin, WAY);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// From 10 m above, looking down, north at the top.
    fn down() -> View {
        View {
            eye: Vec3::new(0.0, 10.0, 0.0),
            forward: -Vec3::Y,
            up: -Vec3::Z,
            fov_y: std::f32::consts::FRAC_PI_2,
            near: 0.1,
            far: 100.0,
            focus: None,
        }
    }

    #[test]
    fn ground_and_ways_are_drawn_where_the_camera_sees_them() {
        let (size, black) = (200usize, [0u8, 0, 0, 255]);
        let mut rgba: Vec<u8> = black.repeat(size * size);
        // A square of ground east of the middle, and a way along its south side.
        let at = |x: f32, z: f32| Vec3::new(x, 0.0, z);
        let drawing = NavDrawing {
            triangles: vec![
                ([at(2.0, -3.0), at(2.0, 3.0), at(8.0, 3.0)], 0),
                ([at(2.0, -3.0), at(8.0, 3.0), at(8.0, -3.0)], 0),
            ],
            links: Vec::new(),
            paths: vec![(1, vec![at(-6.0, 6.0), at(6.0, 6.0)])],
        };
        draw(&mut rgba, size as u32, size as u32, down(), &drawing);
        let pixel = |x: usize, y: usize| &rgba[(y * size + x) * 4..][..3];
        // 10 m from the middle of the picture are 100 pixels.
        assert_eq!(pixel(150, 100), [21, 53, 89]);
        // The diagonal between the two triangles is tinted once and not outlined.
        assert_eq!(pixel(149, 99), pixel(150, 100));
        // The west side of the square is an outline.
        assert!(pixel(120, 100)[2] > 89);
        assert_eq!(pixel(50, 100), [0, 0, 0]);
        assert_eq!(pixel(100, 160), WAY);
    }

    #[test]
    fn what_reaches_behind_the_camera_is_cut_off() {
        let view = View {
            eye: Vec3::new(0.0, 1.0, 0.0),
            forward: -Vec3::Z,
            up: Vec3::Y,
            ..down()
        };
        let mut rgba: Vec<u8> = vec![0; 100 * 100 * 4];
        let at = |x: f32, z: f32| Vec3::new(x, 0.0, z);
        let drawing = NavDrawing {
            triangles: vec![([at(-5.0, 5.0), at(5.0, 5.0), at(0.0, -20.0)], 0)],
            // Its arch is 0.75 m high, under the camera's eye.
            links: vec![(at(0.0, 3.0), at(0.0, -3.0), true)],
            paths: Vec::new(),
        };
        draw(&mut rgba, 100, 100, view, &drawing);
        // Ground and link below the horizon, nothing above it.
        assert!(rgba[(90 * 100 + 50) * 4 + 2] > 0);
        assert!(rgba[..40 * 100 * 4].iter().all(|&v| v == 0));
    }
}
