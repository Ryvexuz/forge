//! The right answers, worked out the slow way: every triangle, every direction. No tree and no search
//! that could stop too early, so it can judge any engine from outside.
#![allow(dead_code)]

use mesh_kernel::vec3::Vec3;

/// A few random numbers, the same ones each time.
pub struct Dice(pub u64);

impl Dice {
    pub fn unit(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) >> 11) as f64 / (1_u64 << 53) as f64
    }

    pub fn between(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * self.unit()
    }

    pub fn point(&mut self, low: Vec3, high: Vec3) -> Vec3 {
        Vec3::new(
            self.between(low.x, high.x),
            self.between(low.y, high.y),
            self.between(low.z, high.z),
        )
    }

    pub fn way(&mut self) -> Vec3 {
        loop {
            let v = self.point(Vec3::new(-1.0, -1.0, -1.0), Vec3::new(1.0, 1.0, 1.0));
            let length = v.length();
            if length > 0.1 && length < 1.0 {
                return v * (1.0 / length);
            }
        }
    }
}

pub fn on_segment(p: Vec3, a: Vec3, b: Vec3) -> Vec3 {
    let ab = b - a;
    let square = ab.dot(ab);
    if square == 0.0 {
        return a;
    }
    a + ab * ((p - a).dot(ab) / square).clamp(0.0, 1.0)
}

/// Closest point of a triangle: its plane if the foot is inside, or the best of its three sides.
pub fn on_triangle(p: Vec3, [a, b, c]: [Vec3; 3]) -> Vec3 {
    let n = (b - a).cross(c - a);
    let square = n.dot(n);
    let mut best = on_segment(p, a, b);
    for (s, e) in [(b, c), (c, a)] {
        let q = on_segment(p, s, e);
        if (p - q).length() < (p - best).length() {
            best = q;
        }
    }
    if square > 0.0 {
        let q = p - n * ((p - a).dot(n) / square);
        let inside = [(a, b), (b, c), (c, a)]
            .iter()
            .all(|&(s, e)| (e - s).cross(q - s).dot(n) >= 0.0);
        if inside && (p - q).length() < (p - best).length() {
            best = q;
        }
    }
    best
}

pub fn closest(p: Vec3, vertices: &[Vec3], triangles: &[[usize; 3]]) -> f64 {
    triangles.iter().fold(f64::INFINITY, |best, t| {
        best.min((p - on_triangle(p, t.map(|i| vertices[i]))).length())
    })
}

/// How often the mesh goes around the point: one inside of a closed one, zero outside.
pub fn winding(p: Vec3, vertices: &[Vec3], triangles: &[[usize; 3]]) -> f64 {
    let mut total = 0.0;
    for t in triangles {
        let [a, b, c] = t.map(|i| vertices[i] - p);
        let (la, lb, lc) = (a.length(), b.length(), c.length());
        let below = la * lb * lc + a.dot(b) * lc + b.dot(c) * la + c.dot(a) * lb;
        total += 2.0 * a.dot(b.cross(c)).atan2(below);
    }
    total / (4.0 * std::f64::consts::PI)
}

/// When a ray first meets a triangle.
pub fn ray(from: Vec3, way: Vec3, vertices: &[Vec3], triangles: &[[usize; 3]]) -> Option<f64> {
    let mut best: Option<f64> = None;
    for t in triangles {
        let [a, b, c] = t.map(|i| vertices[i]);
        let n = (b - a).cross(c - a);
        let facing = n.dot(way);
        if facing == 0.0 {
            continue;
        }
        let time = (a - from).dot(n) / facing;
        let q = from + way * time;
        let inside = [(a, b), (b, c), (c, a)]
            .iter()
            .all(|&(s, e)| (e - s).cross(q - s).dot(n) >= 0.0);
        if time >= 0.0 && inside && best.is_none_or(|b| time < b) {
            best = Some(time);
        }
    }
    best
}

pub fn bounds(points: &[Vec3]) -> (Vec3, Vec3) {
    let far = f64::INFINITY;
    points.iter().fold(
        (Vec3::new(far, far, far), Vec3::new(-far, -far, -far)),
        |(low, high), p| {
            (
                Vec3::new(low.x.min(p.x), low.y.min(p.y), low.z.min(p.z)),
                Vec3::new(high.x.max(p.x), high.y.max(p.y), high.z.max(p.z)),
            )
        },
    )
}

pub fn boxes_meet(a: (Vec3, Vec3), b: (Vec3, Vec3)) -> bool {
    a.0.x <= b.1.x
        && b.0.x <= a.1.x
        && a.0.y <= b.1.y
        && b.0.y <= a.1.y
        && a.0.z <= b.1.z
        && b.0.z <= a.1.z
}

/// How far `b` has to go along `way` (one long) until it is past `a`.
pub fn overlap(a: &[Vec3], b: &[Vec3], way: Vec3) -> f64 {
    let far = a.iter().map(|p| p.dot(way)).fold(f64::MIN, f64::max);
    let near = b.iter().map(|p| p.dot(way)).fold(f64::MAX, f64::min);
    far - near
}

fn between_segments(a: Vec3, b: Vec3, c: Vec3, d: Vec3) -> f64 {
    // The ends against the other segment, and the two lines if they are closest between the ends.
    let mut best = (a - on_segment(a, c, d)).length();
    best = best.min((b - on_segment(b, c, d)).length());
    best = best.min((c - on_segment(c, a, b)).length());
    best = best.min((d - on_segment(d, a, b)).length());
    let (u, v, w) = (b - a, d - c, a - c);
    let (uu, uv, vv, uw, vw) = (u.dot(u), u.dot(v), v.dot(v), u.dot(w), v.dot(w));
    let below = uu * vv - uv * uv;
    if below > 0.0 {
        let (s, t) = ((uv * vw - vv * uw) / below, (uu * vw - uv * uw) / below);
        if (0.0..=1.0).contains(&s) && (0.0..=1.0).contains(&t) {
            best = best.min((a + u * s - (c + v * t)).length());
        }
    }
    best
}

/// The gap between what two sets of points are stretched to; less than zero is how deep they are in
/// each other. Goes through every pair of points as if it were an edge and every three as if they were
/// a face: those that are not only give answers that are too large. So this is for few points.
pub fn gap(a: &[Vec3], b: &[Vec3]) -> f64 {
    let pairs = |p: &[Vec3]| {
        let mut all = Vec::new();
        for i in 0..p.len() {
            for j in 0..i {
                all.push((p[i], p[j]));
            }
        }
        all
    };
    let threes = |p: &[Vec3]| {
        let mut all = Vec::new();
        for i in 0..p.len() {
            for j in 0..i {
                for k in 0..j {
                    all.push([p[i], p[j], p[k]]);
                }
            }
        }
        all
    };
    let (pairs_a, pairs_b, threes_a, threes_b) = (pairs(a), pairs(b), threes(a), threes(b));
    let mut depth = f64::INFINITY;
    let mut ask = |way: Vec3, size: f64| {
        let length = way.length();
        // The direction of what is almost nothing is noise, but any direction gives a safe answer.
        if length > 1e-14 * size && length > 0.0 {
            let way = way * (1.0 / length);
            depth = depth.min(overlap(a, b, way)).min(overlap(a, b, -way));
        }
    };
    for t in threes_a.iter().chain(&threes_b) {
        let (u, v) = (t[1] - t[0], t[2] - t[0]);
        ask(u.cross(v), u.length() * v.length());
    }
    for (p, q) in &pairs_a {
        for (r, s) in &pairs_b {
            let (u, v) = (*q - *p, *s - *r);
            ask(u.cross(v), u.length() * v.length());
        }
    }
    if depth > 0.0 && depth.is_finite() {
        return -depth;
    }
    let mut best = f64::INFINITY;
    for &p in a {
        for &t in &threes_b {
            best = best.min((p - on_triangle(p, t)).length());
        }
    }
    for &p in b {
        for &t in &threes_a {
            best = best.min((p - on_triangle(p, t)).length());
        }
    }
    for &(p, q) in &pairs_a {
        for &(r, s) in &pairs_b {
            best = best.min(between_segments(p, q, r, s));
        }
    }
    best
}

/// The least gap of any triangle to what the points are stretched to.
pub fn mesh_gap(
    points: &[Vec3],
    vertices: &[Vec3],
    triangles: &[[usize; 3]],
    reach: f64,
) -> Option<f64> {
    let (low, high) = bounds(points);
    let more = Vec3::new(reach, reach, reach);
    let room = (low - more, high + more);
    triangles
        .iter()
        .map(|t| t.map(|i| vertices[i]))
        .filter(|t| boxes_meet(bounds(t), room))
        .map(|t| gap(&t, points))
        .filter(|&g| g <= reach)
        .min_by(f64::total_cmp)
}

pub fn corners(centre: Vec3, half: Vec3) -> Vec<Vec3> {
    (0..8)
        .map(|i| {
            let side = |bit: u32, h: f64| if i >> bit & 1 == 0 { -h } else { h };
            centre + Vec3::new(side(0, half.x), side(1, half.y), side(2, half.z))
        })
        .collect()
}
