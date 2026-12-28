//! Rays that the processor follows through the same trees as the card. They are few, and the answer is there at once.
use super::super::{Rows, Vec3, cross, dot, sub};
use super::Thing;
use super::shape::Shape;
use super::tree::{Quad, Span};

/// All that rays may meet in this frame.
pub(super) struct Scene<'a> {
    pub boxes: &'a [Quad],
    /// What the last boxes hold: which thing, and which branch of its tree.
    pub held: &'a [(usize, u32)],
    pub things: &'a [(&'a Shape, &'a Rows, Span)],
    /// From the world to each of them.
    pub back: &'a [Thing],
}

/// Less than this of a surface counts as nothing, out of 255.
const SOLID: u32 = 128;

struct Ray {
    start: Vec3,
    dir: Vec3,
    over: Vec3,
}

impl Ray {
    fn new(start: Vec3, dir: Vec3) -> Self {
        let over = dir.map(|v| 1.0 / if v.abs() < 1e-12 { 1e-12 } else { v });
        Self { start, dir, over }
    }

    fn meets(&self, [low, high]: Span, limit: f32) -> bool {
        let (mut near, mut far) = (0.0_f32, limit);
        for k in 0..3 {
            let a = (low[k] - self.start[k]) * self.over[k];
            let b = (high[k] - self.start[k]) * self.over[k];
            near = near.max(a.min(b));
            far = far.min(a.max(b));
        }
        near <= far * 1.000_001
    }
}

/// Goes through the boxes along a ray. `look` gets what the last ones hold, and says how far to go on.
fn walk(
    boxes: &[Quad],
    root: u32,
    ray: &Ray,
    mut limit: f32,
    mut look: impl FnMut(usize, f32) -> f32,
) -> f32 {
    let mut open = vec![root];
    while let Some(at) = open.pop() {
        let (first, count) = (at & 0x00ff_ffff, at >> 24);
        if count > 0 {
            for i in first..first + count {
                limit = look(i as usize, limit);
            }
        } else if let Some(quad) = boxes.get(first as usize) {
            let met = quad.parts().filter(|(_, span)| ray.meets(*span, limit));
            open.extend(met.map(|(inside, _)| inside));
        }
    }
    limit
}

impl Scene<'_> {
    /// How far one gets from `start` along `dir` without meeting anything, up to `limit`.
    pub(super) fn free(&self, start: Vec3, dir: Vec3, limit: f32) -> f32 {
        let ray = Ray::new(start, dir);
        walk(self.boxes, 0, &ray, limit, |held, limit| {
            let Some((thing, inside)) = self.held.get(held) else {
                return limit;
            };
            let (shape, back) = (self.things[*thing].0, &self.back[*thing].rows);
            let of =
                |v: Vec3, w: f32| back.map(|r| r[0] * v[0] + r[1] * v[1] + r[2] * v[2] + r[3] * w);
            let own = Ray::new(of(start, 1.0), of(dir, 0.0));
            walk(&shape.quads, *inside, &own, limit, |i, limit| {
                let t = &shape.triangles[i];
                if t.color >> 24 < SOLID {
                    return limit;
                }
                let (ab, ac) = (sub(t.b, t.a), sub(t.c, t.a));
                let p = cross(own.dir, ac);
                let size = dot(ab, p);
                let over = 1.0 / if size == 0.0 { 1e-30 } else { size };
                let s = sub(own.start, t.a);
                let q = cross(s, ab);
                let (u, v) = (dot(s, p) * over, dot(own.dir, q) * over);
                let away = dot(ac, q) * over;
                if u >= 0.0 && v >= 0.0 && u + v <= 1.0 && away > 0.0 && away < limit {
                    away
                } else {
                    limit
                }
            })
        })
    }
}
