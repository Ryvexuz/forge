//! How deep two convex shapes are in each other, and the shortest way out.
//!
//! The differences of all their points are a convex shape too, and the two overlap where zero is inside of
//! it. The way out leads through its face nearest to zero. This one is found as in EPA (Gino van den Bergen,
//! "Proximity Queries and Penetration Depth Computation on 3D Game Objects", 2001): from four points of it
//! around zero the nearest face is pushed out again and again until there is nothing beyond. All but the
//! search for corners is done with `f64`, as in [`crate::distance`].

use foundation::vec::DVec3;

use crate::distance::{Cloud, Cores, Corner, Ends, Place, on_triangle};
use crate::simd::{Wide, on_widest};

/// Seven are usual. Round shapes with their centres in one place need most, as all ways out are about as long:
/// 106 for stones of 20,000 corners.
const MOST_ROUNDS: usize = 250;
const MOST_CORNERS: usize = MOST_ROUNDS + 4;
/// A closed surface of triangles has twice as many of them as corners, less four.
const MOST_FACES: usize = 2 * MOST_CORNERS;

#[derive(Clone, Copy)]
struct Face {
    corners: [u8; 3],
    /// Out of the shape, of length one; zero if the face has no area.
    normal: DVec3,
    /// How far it is from zero, below that if zero is outside. Endless if the face has no area.
    far: f64,
}

impl Face {
    const NONE: Self = Self {
        corners: [0; 3],
        normal: DVec3::ZERO,
        far: f64::INFINITY,
    };
}

/// The part of the shape that is known.
struct Known {
    corners: [Corner; MOST_CORNERS],
    count: usize,
    faces: [Face; MOST_FACES],
    face_count: usize,
}

on_widest! {
    /// The shortest way out for points of two shapes that overlap, seen like [`crate::distance::cores`]; the
    /// gap is below zero. `ends` are the corners where that found so and become those that the way out leads
    /// between. `None` if neither has any volume.
    pub(crate) fn depth(a: &Cloud<'_>, b: &Cloud<'_>, b_in_a: &Place, ends: &mut Ends) -> Option<Cores> = depth_wide;
}

/// The point of the difference that is farthest along `way`.
#[inline(always)]
fn farthest<W: Wide>((a, b, b_in_a): (&Cloud, &Cloud, &Place), way: DVec3) -> Corner {
    let ends = (a.farthest::<W>(-way), b.farthest::<W>(b_in_a.way_in(way)));
    Corner::of((a, b, b_in_a), ends.0, ends.1)
}

#[inline(always)]
pub(crate) fn depth_wide<W: Wide>(
    a: &Cloud<'_>,
    b: &Cloud<'_>,
    b_in_a: &Place,
    ends: &mut Ends,
) -> Option<Cores> {
    let shapes = (a, b, b_in_a);
    let mut known = Known {
        corners: [Corner::of(shapes, 0, 0); MOST_CORNERS],
        count: usize::from(ends.count).min(4),
        faces: [Face::NONE; MOST_FACES],
        face_count: 0,
    };
    for i in 0..known.count {
        known.corners[i] = Corner::of(shapes, ends.a[i], ends.b[i]);
    }
    let size = first_four::<W>(shapes, &mut known)?;

    // Of all ways that were tried the one that is shortest, with a face there.
    let mut best = (f64::INFINITY, DVec3::ZERO, [0; 3]);
    for _ in 0..MOST_ROUNDS {
        let mut nearest = 0;
        for i in 1..known.face_count {
            if known.faces[i].far < known.faces[nearest].far {
                nearest = i;
            }
        }
        let face = known.faces[nearest];
        if face.far == f64::INFINITY {
            break;
        }
        let next = farthest::<W>(shapes, face.normal);
        let far = next.w.dot(face.normal);
        // No way is shorter than to the nearest face. Of two that are as short the last has its face.
        let done = far - face.far <= 1e-7 * size;
        if far < best.0 || done {
            best = (far, face.normal, face.corners);
        }
        if done || !known.add(next, nearest) {
            break;
        }
    }
    let (far, normal, corners) = best;
    if far == f64::INFINITY {
        return None;
    }
    // Zero straight through the face, and how far that is beside it: if several lie in one plane, only one of
    // them has it.
    let through = |corners: [u8; 3]| {
        let [p, q, r] = corners.map(|i| {
            let w = known.corners[usize::from(i)].w;
            w - normal * w.dot(normal)
        });
        let parts = on_triangle(p, q, r);
        let beside = p * parts[0] + q * parts[1] + r * parts[2];
        let all = parts[0] + parts[1] + parts[2];
        ((beside * (1.0 / all)).length_sq(), parts, corners)
    };
    let mut place = through(corners);
    for face in &known.faces[..known.face_count] {
        if place.0 > 1e-14 * size * size
            && (face.far - far).abs() <= 1e-7 * size
            && face.normal.dot(normal) > 1.0 - 1e-9
        {
            let other = through(face.corners);
            if other.0 < place.0 {
                place = other;
            }
        }
    }
    let (_, parts, corners) = place;
    let corners = corners.map(|i| known.corners[usize::from(i)]);
    let all: f64 = parts.iter().sum();
    let (mut pa, mut pb) = (DVec3::ZERO, DVec3::ZERO);
    *ends = Ends::default();
    for (corner, part) in corners.iter().zip(parts) {
        if part > 0.0 {
            pa += a.point(corner.ia) * (part / all);
            pb += b.point(corner.ib) * (part / all);
            let i = usize::from(ends.count);
            (ends.a[i], ends.b[i]) = (corner.ia, corner.ib);
            ends.count += 1;
        }
    }
    // Without rounds left the face is not quite as far out as the way leads. The points then keep to the way.
    let pb = b_in_a.point(pb);
    let short = far - (pb - pa).dot(normal);
    Some(Cores {
        gap: -far,
        normal: -normal,
        a: pa,
        b: pb + normal * short,
    })
}

/// Goes on from the corners that there are to four with some volume between them, and says how large the
/// shape is about.
#[inline(always)]
fn first_four<W: Wide>(shapes: (&Cloud, &Cloud, &Place), known: &mut Known) -> Option<f64> {
    // A place far from the rest of the shape on both sides of it gives its size.
    let mut size = 0f64;
    for axis in [DVec3::X, DVec3::Y, DVec3::Z] {
        let ends = [axis, -axis].map(|way| farthest::<W>(shapes, way).w);
        size = size.max((ends[0] - ends[1]).dot(axis));
    }
    let least = 1e-6 * size;
    if known.count == 0 {
        known.count = 1;
    }
    // Those from the search before may lie in one plane or on one line.
    let mut kept = 1;
    for i in 1..known.count {
        let corner = known.corners[i];
        if off(&known.corners[..kept], corner.w) > least {
            known.corners[kept] = corner;
            kept += 1;
        }
    }
    known.count = kept;
    while known.count < 4 {
        let w = |i: usize| known.corners[i].w;
        let ways = match known.count {
            1 => [DVec3::X, DVec3::Y, DVec3::Z],
            2 => {
                let along = w(1) - w(0);
                let size = along.abs();
                let other = if size.x <= size.y && size.x <= size.z {
                    DVec3::X
                } else if size.y <= size.z {
                    DVec3::Y
                } else {
                    DVec3::Z
                };
                let aside = along.cross(other);
                [aside, along.cross(aside), DVec3::ZERO]
            }
            _ => {
                let up = (w(1) - w(0)).cross(w(2) - w(0));
                [up, DVec3::ZERO, DVec3::ZERO]
            }
        };
        let mut best = (least, None);
        for way in ways {
            for way in [way, -way] {
                let corner = farthest::<W>(shapes, way);
                let far = off(&known.corners[..known.count], corner.w);
                if far > best.0 {
                    best = (far, Some(corner));
                }
            }
        }
        known.corners[known.count] = best.1?;
        known.count += 1;
    }
    for [i, j, k, other] in [[0, 1, 2, 3], [0, 1, 3, 2], [0, 2, 3, 1], [1, 2, 3, 0]] {
        let w = |i: u8| known.corners[usize::from(i)].w;
        let up = (w(j) - w(i)).cross(w(k) - w(i));
        let inside = up.dot(w(other) - w(i)) < 0.0;
        known.face(if inside { [i, j, k] } else { [i, k, j] });
    }
    Some(size)
}

/// How far a point is from the point, the line or the plane through up to three.
#[inline(always)]
fn off(from: &[Corner], w: DVec3) -> f64 {
    let way = w - from[0].w;
    match from.len() {
        1 => way.length(),
        2 => {
            let along = from[1].w - from[0].w;
            along.cross(way).length() / along.length()
        }
        3 => {
            let up = (from[1].w - from[0].w).cross(from[2].w - from[0].w);
            up.dot(way).abs() / up.length()
        }
        _ => 0.0,
    }
}

impl Known {
    #[inline(always)]
    fn face(&mut self, corners: [u8; 3]) {
        let [a, b, c] = corners.map(|i| self.corners[usize::from(i)].w);
        let up = (b - a).cross(c - a);
        let size = up.length();
        let long = (b - a).length_sq().max((c - a).length_sq());
        self.faces[self.face_count] = if size > 1e-12 * long {
            let normal = up * (1.0 / size);
            Face {
                corners,
                normal,
                far: normal.dot(a),
            }
        } else {
            Face {
                corners,
                ..Face::NONE
            }
        };
        self.face_count += 1;
    }

    /// Takes away the face number `first` and all that `corner` is in front of around it, and puts others from
    /// there to the rim of the hole. False if there is no room, or if rounding leaves nothing to do.
    #[inline(always)]
    fn add(&mut self, corner: Corner, first: usize) -> bool {
        let known = self.corners[..self.count].iter();
        if known
            .clone()
            .any(|c| (c.ia, c.ib) == (corner.ia, corner.ib))
        {
            return false;
        }
        // Those that go come to the end of the list, from `goes` on. Only what hangs together with the first
        // goes: about faces without any width rounding may say anything, and that would leave two holes.
        let mut goes = self.face_count - 1;
        self.faces.swap(first, goes);
        let mut rim = [[0u8; 2]; MOST_FACES];
        let mut open = 0;
        let mut next = self.face_count;
        while next > goes {
            next -= 1;
            let [a, b, c] = self.faces[next].corners;
            for [from, to] in [[a, b], [b, c], [c, a]] {
                let twin = |face: &Face| {
                    let [a, b, c] = face.corners;
                    [[a, b], [b, c], [c, a]].contains(&[to, from])
                };
                // Between two that go there is no rim.
                if self.faces[goes..self.face_count].iter().any(twin) {
                    continue;
                }
                let beyond = self.faces[..goes].iter().position(twin);
                match beyond {
                    Some(i) if corner.w.dot(self.faces[i].normal) > self.faces[i].far => {
                        goes -= 1;
                        self.faces.swap(i, goes);
                    }
                    _ => {
                        rim[open] = [from, to];
                        open += 1;
                    }
                }
            }
        }
        if self.count == MOST_CORNERS || open < 3 || goes + open > MOST_FACES {
            return false;
        }
        self.face_count = goes;
        self.corners[self.count] = corner;
        self.count += 1;
        for &[from, to] in &rim[..open] {
            self.face([from, to, (self.count - 1) as u8]);
        }
        true
    }
}
