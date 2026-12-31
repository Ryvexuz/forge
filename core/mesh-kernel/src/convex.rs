//! How far two convex shapes are apart, or how deep they are in each other, and where.
//!
//! Apart: GJK, set up like Box3D's `distance.c` (MIT, © Erin Catto) and with the closest part of a
//! tetrahedron as in Ericson, "Real-Time Collision Detection", 5.1. In each other: the shape that all
//! differences of their points make is grown from inside where it is closest to zero, as in van den
//! Bergen, "Proximity Queries and Penetration Depth Computation on 3D Game Objects" (2001), but it may
//! start anywhere: a face that has zero in front of it counts as less than nothing and grows first.
//! So shapes that only touch need no special care.

use crate::vec3::Vec3;

/// A convex shape, known by which of its points lies farthest in a direction.
pub(crate) trait Convex {
    fn farthest(&self, way: Vec3) -> Vec3;
    /// Any point of it.
    fn some(&self) -> Vec3;
}

impl Convex for [Vec3; 3] {
    #[inline]
    fn farthest(&self, way: Vec3) -> Vec3 {
        let [a, b, c] = self.map(|p| p.dot(way));
        if a >= b && a >= c {
            self[0]
        } else if b >= c {
            self[1]
        } else {
            self[2]
        }
    }

    fn some(&self) -> Vec3 {
        self[0]
    }
}

pub(crate) struct Cuboid {
    pub centre: Vec3,
    pub half: Vec3,
}

impl Convex for Cuboid {
    #[inline]
    fn farthest(&self, way: Vec3) -> Vec3 {
        let side = |way: f64, half: f64| if way < 0.0 { -half } else { half };
        let half = Vec3::new(
            side(way.x, self.half.x),
            side(way.y, self.half.y),
            side(way.z, self.half.z),
        );
        self.centre + half
    }

    fn some(&self) -> Vec3 {
        self.centre
    }
}

/// Points, by fours: `x`, `y` and `z`. The last one stands in for those that are missing.
pub(crate) struct Points(Vec<[[f64; 4]; 3]>);

impl Points {
    /// Each multiplied by `scale`. `None` without any.
    pub fn new(points: &[Vec3], scale: f64) -> Option<Self> {
        let last = points.last()?;
        Some(Self(
            points
                .chunks(4)
                .map(|four| {
                    let p: [Vec3; 4] =
                        std::array::from_fn(|i| *four.get(i).unwrap_or(last) * scale);
                    [p.map(|p| p.x), p.map(|p| p.y), p.map(|p| p.z)]
                })
                .collect(),
        ))
    }

    /// The corners of the box around them.
    pub fn bounds(&self) -> (Vec3, Vec3) {
        let mut low = [f64::INFINITY; 3];
        let mut high = [f64::NEG_INFINITY; 3];
        for four in &self.0 {
            for axis in 0..3 {
                for x in four[axis] {
                    low[axis] = low[axis].min(x);
                    high[axis] = high[axis].max(x);
                }
            }
        }
        let [low, high] = [low, high].map(|[x, y, z]| Vec3::new(x, y, z));
        (low, high)
    }
}

impl Convex for Points {
    fn farthest(&self, way: Vec3) -> Vec3 {
        let mut far = [f64::NEG_INFINITY; 4];
        let mut at = [0_u64; 4];
        for (block, [x, y, z]) in self.0.iter().enumerate() {
            for i in 0..4 {
                let along = way.x * x[i] + way.y * y[i] + way.z * z[i];
                let farther = along > far[i];
                far[i] = if farther { along } else { far[i] };
                at[i] = if farther { block as u64 } else { at[i] };
            }
        }
        let best = (1..4).fold(0, |best, i| if far[i] > far[best] { i } else { best });
        let [x, y, z] = &self.0[at[best] as usize];
        Vec3::new(x[best], y[best], z[best])
    }

    fn some(&self) -> Vec3 {
        let [x, y, z] = &self.0[0];
        Vec3::new(x[0], y[0], z[0])
    }
}

/// A point of the first shape, one of the second, and the way from the second to the first.
#[derive(Clone, Copy)]
struct Corner {
    a: Vec3,
    b: Vec3,
    between: Vec3,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Meeting {
    /// Less than zero is how deep they are in each other.
    pub gap: f64,
    pub on_a: Vec3,
    pub on_b: Vec3,
    /// One long, from `a` to `b`: along it `b` gets away soonest.
    pub normal: Vec3,
}

fn corner(a: &impl Convex, b: &impl Convex, way: Vec3) -> Corner {
    let (a, b) = (a.farthest(way), b.farthest(-way));
    Corner {
        a,
        b,
        between: a - b,
    }
}

/// Up to four corners and how much each counts for the point closest to zero.
struct Simplex {
    corners: [Corner; 4],
    parts: [f64; 4],
    count: usize,
}

impl Simplex {
    fn keep<const N: usize>(&mut self, which: [usize; N], parts: [f64; N]) {
        let old = self.corners;
        for (i, (which, part)) in which.into_iter().zip(parts).enumerate() {
            self.corners[i] = old[which];
            self.parts[i] = part;
        }
        self.count = N;
    }

    fn sum(&self, of: impl Fn(&Corner) -> Vec3) -> Vec3 {
        (0..self.count).fold(Vec3::default(), |sum, i| {
            sum + of(&self.corners[i]) * self.parts[i]
        })
    }

    /// Leaves only the corners that the closest point lies between. False if zero is inside of all four.
    fn reduce(&mut self) -> bool {
        let p = self.corners.map(|c| c.between);
        match self.count {
            1 => self.parts[0] = 1.0,
            2 => self.line(p, [0, 1]),
            3 => self.face(p, [0, 1, 2]),
            _ => return self.solid(p),
        }
        true
    }

    fn line(&mut self, p: [Vec3; 4], [a, b]: [usize; 2]) {
        let side = p[b] - p[a];
        let (along, whole) = (-p[a].dot(side), side.dot(side));
        if along <= 0.0 || whole == 0.0 {
            self.keep([a], [1.0]);
        } else if along >= whole {
            self.keep([b], [1.0]);
        } else {
            let t = along / whole;
            self.keep([a, b], [1.0 - t, t]);
        }
    }

    fn face(&mut self, p: [Vec3; 4], [a, b, c]: [usize; 3]) {
        let (ab, ac) = (p[b] - p[a], p[c] - p[a]);
        let (d1, d2) = (-ab.dot(p[a]), -ac.dot(p[a]));
        if d1 <= 0.0 && d2 <= 0.0 {
            return self.keep([a], [1.0]);
        }
        let (d3, d4) = (-ab.dot(p[b]), -ac.dot(p[b]));
        if d3 >= 0.0 && d4 <= d3 {
            return self.keep([b], [1.0]);
        }
        let vc = d1 * d4 - d3 * d2;
        if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
            return self.line(p, [a, b]);
        }
        let (d5, d6) = (-ab.dot(p[c]), -ac.dot(p[c]));
        if d6 >= 0.0 && d5 <= d6 {
            return self.keep([c], [1.0]);
        }
        let vb = d5 * d2 - d1 * d6;
        if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
            return self.line(p, [a, c]);
        }
        let va = d3 * d6 - d5 * d4;
        if va <= 0.0 && d4 >= d3 && d5 >= d6 {
            return self.line(p, [b, c]);
        }
        let whole = va + vb + vc;
        self.keep([a, b, c], [va / whole, vb / whole, vc / whole]);
    }

    fn solid(&mut self, p: [Vec3; 4]) -> bool {
        let mut best: Option<(f64, Self)> = None;
        for [a, b, c, other] in [[0, 1, 2, 3], [0, 2, 3, 1], [0, 3, 1, 2], [1, 3, 2, 0]] {
            let n = (p[b] - p[a]).cross(p[c] - p[a]);
            let (zero, inner) = (-p[a].dot(n), (p[other] - p[a]).dot(n));
            // Zero is on the same side as the fourth corner: this face does not part them.
            if zero * inner > 0.0 {
                continue;
            }
            let mut face = Self {
                corners: self.corners,
                parts: [0.0; 4],
                count: 3,
            };
            face.face(p, [a, b, c]);
            let at = face.sum(|c| c.between);
            let square = at.dot(at);
            if best.as_ref().is_none_or(|(least, _)| square < *least) {
                best = Some((square, face));
            }
        }
        let Some((_, face)) = best else { return false };
        *self = face;
        true
    }
}

/// Where they are closest, or how deep they are in each other; `None` if it is farther than `reach`.
pub(crate) fn meet(a: &impl Convex, b: &impl Convex, reach: f64) -> Option<Meeting> {
    let start = a.some() - b.some();
    let first = corner(
        a,
        b,
        if start == Vec3::default() {
            Vec3::new(1.0, 0.0, 0.0)
        } else {
            -start
        },
    );
    let mut simplex = Simplex {
        corners: [first; 4],
        parts: [1.0, 0.0, 0.0, 0.0],
        count: 1,
    };
    let mut size = first.between.length();
    let mut closest = first.between;
    for _ in 0..100 {
        let square = closest.dot(closest);
        // Closer than what the numbers can tell: they touch, and growing finds the direction.
        if square <= (size * 1e-13) * (size * 1e-13) {
            return grow(a, b, &simplex);
        }
        let next = corner(a, b, -closest);
        size = size.max(next.between.length());
        let along = next.between.dot(closest);
        // Nothing of the second is nearer to the first than this along the way between them.
        if along > 0.0 && along * along > square * reach * reach {
            return None;
        }
        let known = simplex.corners[..simplex.count]
            .iter()
            .any(|c| c.between == next.between);
        if known || square - along <= 1e-15 * square {
            break;
        }
        let before = (simplex.corners, simplex.parts, simplex.count);
        simplex.corners[simplex.count] = next;
        simplex.count += 1;
        if !simplex.reduce() {
            return grow(a, b, &simplex);
        }
        let now = simplex.sum(|c| c.between);
        // No nearer than before: that is as good as the numbers get.
        if now.dot(now) >= square {
            (simplex.corners, simplex.parts, simplex.count) = before;
            break;
        }
        closest = now;
    }
    let mut gap = closest.length();
    let mut normal = closest * (-1.0 / gap);
    if simplex.count == 3 {
        // The face knows its direction better than a small gap between large numbers does.
        let [p, q, r] = [0, 1, 2].map(|i| simplex.corners[i].between);
        let (u, v) = (q - p, r - p);
        let across = u.cross(v);
        if across.length() > 1e-6 * u.length() * v.length() {
            let across = across.normalized();
            normal = if across.dot(closest) > 0.0 {
                -across
            } else {
                across
            };
            gap = -p.dot(normal);
        }
    }
    (gap <= reach).then(|| Meeting {
        gap,
        on_a: simplex.sum(|c| c.a),
        on_b: simplex.sum(|c| c.b),
        normal,
    })
}

#[derive(Clone, Copy)]
struct Face {
    corners: [usize; 3],
    normal: Vec3,
    /// How far zero is behind it.
    behind: f64,
}

struct Growing {
    corners: Vec<Corner>,
    faces: Vec<Face>,
}

impl Growing {
    fn add(&mut self, [a, b, c]: [usize; 3]) {
        let [p, q, r] = [a, b, c].map(|i| self.corners[i].between);
        let normal = (q - p).cross(r - p).normalized();
        // Three points in line have no face; zero is behind it so far that it never gets its turn.
        let behind = if normal == Vec3::default() {
            f64::INFINITY
        } else {
            p.dot(normal)
        };
        self.faces.push(Face {
            corners: [a, b, c],
            normal,
            behind,
        });
    }
}

/// How deep they are in each other.
fn grow(a: &impl Convex, b: &impl Convex, simplex: &Simplex) -> Option<Meeting> {
    let size = std::cell::Cell::new(0.0_f64);
    let seen = |way: Vec3| {
        let c = corner(a, b, way);
        size.set(size.get().max(c.between.length()));
        c
    };
    // Four corners that are far from being in one plane, starting from what the search ended with.
    let first = simplex.corners[0];
    let mut second = first;
    for &c in &simplex.corners[1..simplex.count] {
        if (c.between - first.between).length() > (second.between - first.between).length() {
            second = c;
        }
    }
    let axes = [
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(0.0, 0.0, 1.0),
    ];
    for way in axes.into_iter().flat_map(|w| [w, -w]) {
        let c = seen(way);
        if (c.between - first.between).length() > (second.between - first.between).length() * 2.0 {
            second = c;
        }
    }
    let line = second.between - first.between;
    let least = 1e-13;
    if line.length() <= least * size.get() {
        // Both are a single point, the same one.
        return Some(touching(simplex, Vec3::new(0.0, 0.0, 1.0)));
    }
    let line = line.normalized();
    let off_line = |c: &Corner| {
        let v = c.between - first.between;
        v - line * v.dot(line)
    };
    let thin = axes
        .into_iter()
        .min_by(|a, b| a.dot(line).abs().total_cmp(&b.dot(line).abs()))
        .unwrap_or(axes[0]);
    let across = line.cross(thin).normalized();
    let mut third = first;
    for way in [across, -across, line.cross(across), -line.cross(across)] {
        let c = seen(way);
        if off_line(&c).length() > off_line(&third).length() {
            third = c;
        }
    }
    if off_line(&third).length() <= least * size.get() {
        return Some(touching(simplex, across));
    }
    let up = line.cross(off_line(&third)).normalized();
    let (above, below) = (seen(up), seen(-up));
    let height = |c: &Corner| (c.between - first.between).dot(up);
    let fourth = if height(&above) >= -height(&below) {
        above
    } else {
        below
    };
    let size = size.get();
    if height(&fourth).abs() <= least * size {
        // All in one plane: a push across it parts them at once.
        return Some(touching(simplex, up));
    }
    let corners = vec![first, second, third, fourth];
    let mut shape = Growing {
        corners,
        faces: Vec::with_capacity(32),
    };
    for [a, b, c, d] in [[0, 1, 2, 3], [0, 2, 3, 1], [0, 3, 1, 2], [1, 3, 2, 0]] {
        let p = |i: usize| shape.corners[i].between;
        let outward = (p(b) - p(a)).cross(p(c) - p(a)).dot(p(d) - p(a)) < 0.0;
        shape.add(if outward { [a, b, c] } else { [a, c, b] });
    }
    let same = 1e-14 * size;
    let mut border: Vec<[usize; 2]> = Vec::new();
    // The best direction so far, asked of the shapes themselves: that is never too little.
    let mut best = (f64::INFINITY, Vec3::default());
    for _ in 0..500 {
        let face = *shape
            .faces
            .iter()
            .min_by(|a, b| a.behind.total_cmp(&b.behind))?;
        let next = corner(a, b, face.normal);
        let far = next.between.dot(face.normal);
        if far < best.0 {
            best = (far, face.normal);
        }
        if far - face.behind <= same.max(1e-15 * far.abs()) || best.0 <= face.behind {
            break;
        }
        // Take away all faces that the new corner is in front of, or in one plane with, and close the hole.
        border.clear();
        shape.faces.retain(|f| {
            let front = (next.between - shape.corners[f.corners[0]].between).dot(f.normal);
            let stays = front < -same && f.behind.is_finite();
            if !stays {
                let [a, b, c] = f.corners;
                for [from, to] in [[a, b], [b, c], [c, a]] {
                    match border.iter().position(|&e| e == [to, from]) {
                        Some(i) => {
                            border.swap_remove(i);
                        }
                        None => border.push([from, to]),
                    }
                }
            }
            stays
        });
        shape.corners.push(next);
        let new = shape.corners.len() - 1;
        for &[from, to] in &border {
            shape.add([from, to, new]);
        }
        if shape.faces.is_empty() {
            break;
        }
    }
    let (depth, normal) = best;
    // Where: in the face whose part of that plane zero is nearest to.
    let mut place: Option<(f64, Simplex)> = None;
    for face in shape
        .faces
        .iter()
        .filter(|f| f.behind <= depth + 1e-9 * size)
    {
        let mut simplex = Simplex {
            corners: [first; 4],
            parts: [0.0; 4],
            count: 3,
        };
        for (to, from) in simplex.corners.iter_mut().zip(face.corners) {
            *to = shape.corners[from];
            to.between = to.between - normal * depth;
        }
        simplex.reduce();
        let off = simplex.sum(|c| c.between).length();
        if place.as_ref().is_none_or(|(least, _)| off < *least) {
            place = Some((off, simplex));
        }
    }
    let (_, simplex) = place?;
    Some(Meeting {
        gap: -depth,
        on_a: simplex.sum(|c| c.a),
        on_b: simplex.sum(|c| c.b),
        normal,
    })
}

/// Where the search found them to touch, for shapes whose differences have no inside.
fn touching(simplex: &Simplex, normal: Vec3) -> Meeting {
    let threes: &[[usize; 3]] = if simplex.count == 4 {
        &[[0, 1, 2], [0, 2, 3], [0, 3, 1], [1, 3, 2]]
    } else {
        &[]
    };
    let mut best: Option<(f64, Simplex)> = None;
    for &three in threes {
        let mut face = Simplex {
            corners: simplex.corners,
            parts: [0.0; 4],
            count: 3,
        };
        face.face(simplex.corners.map(|c| c.between), three);
        let off = face.sum(|c| c.between).length();
        if best.as_ref().is_none_or(|(least, _)| off < *least) {
            best = Some((off, face));
        }
    }
    let at = best.as_ref().map_or(simplex, |(_, face)| face);
    Meeting {
        gap: 0.0,
        on_a: at.sum(|c| c.a),
        on_b: at.sum(|c| c.b),
        normal,
    }
}
