//! One triangle against a sphere, a capsule or a hull, all in the space of the latter.
//!
//! Follows Box3D's `triangle_manifold.c` (MIT, © Erin Catto), which goes back to Dirk Gregorius.
//! Unlike there the plane of a triangle comes from the space of the surface with `f64`, so that
//! slivers and floors of a kilometre have exact ones. What is closest on a triangle and between two
//! lines is found as in Christer Ericson's book "Real-Time Collision Detection".

use foundation::vec::DVec3;

use super::seams::LEAN;
use crate::collide::large::Polygon;
use crate::collide::{BESIDE, opposite_face};
use crate::distance::{Cloud, Cores, Ends, Place, cores};
use crate::hull::{Hull, Plane};
use crate::manifold::{AxisKind, Cache, Feature};
use crate::math::{Mat3, Pose, Vec3};
use crate::simd::{Wide, Wide3};
use crate::tuning::{MOST_HULL, PARALLEL_EDGES, SLOP, SPECULATIVE};

/// The space of the convex shape seen from the surface.
#[derive(Debug, Clone, Copy)]
pub struct Between {
    /// Turns from the convex shape to the surface, and back.
    pub turn: Mat3,
    pub back: Mat3,
    pub at: Vec3,
}

impl Between {
    pub fn new(pose: &Pose) -> Self {
        let turn = pose.turn.to_mat3();
        Self {
            turn,
            back: turn.transpose(),
            at: pose.at,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Triangle {
    pub number: u32,
    /// The number that [`super::seams::Ground`] knows it by.
    pub here: u32,
    pub corners: [Vec3; 3],
    /// Looks out of the front.
    pub plane: Plane,
    /// The shape is known to be in front, wherever its middle is just now.
    pub in_front: bool,
}

impl Triangle {
    /// With the corners in the space of the surface and in that of the convex shape.
    #[inline]
    pub fn new(between: &Between, number: u32, there: &[Vec3; 3], corners: [Vec3; 3]) -> Self {
        let normal = exact_normal(there);
        // Measured from the convex shape, which is near, instead of from the middle of the surface.
        let offset = (DVec3::from(there[0]) - DVec3::from(between.at)).dot(normal);
        Self {
            number,
            here: number,
            corners,
            plane: Plane {
                normal: between.back.mul_vec3(normal.into()),
                offset: offset as f32,
            },
            in_front: false,
        }
    }

    /// From corner `edge` to the next.
    #[inline(always)]
    pub fn edge(&self, edge: usize) -> Vec3 {
        self.corners[(edge + 1) % 3] - self.corners[edge]
    }
}

/// Of length one, out of the front.
#[inline]
pub fn exact_normal(corners: &[Vec3; 3]) -> DVec3 {
    let [a, b, c] = corners.map(DVec3::from);
    let normal = (b - a).cross(c - a);
    normal * (1.0 / normal.length())
}

/// What of the triangle touches, and so has a say in where the normal may point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// The normal is that of the triangle.
    Front,
    /// The normal is that of a face of the hull.
    HullFace,
    Edge(usize),
    Corner(usize),
}

impl Part {
    /// What of the triangle, which was the first of the two, the closest points lay on.
    pub(super) fn between(ends: &Ends) -> Self {
        let of = &ends.a[..usize::from(ends.count).min(4)];
        // Bit `i` is set if corner `i` takes part.
        match of.iter().fold(0, |bits, corner| bits | 1 << corner) {
            1 => Self::Corner(0),
            2 => Self::Corner(1),
            4 => Self::Corner(2),
            3 => Self::Edge(0),
            6 => Self::Edge(1),
            5 => Self::Edge(2),
            _ => Self::Front,
        }
    }
}

/// A point on the convex shape.
#[derive(Debug, Clone, Copy)]
pub struct Spot {
    pub at: Vec3,
    pub gap: f32,
    pub feature: Feature,
    pub triangle: u32,
}

/// How a triangle touches. Its points are at the end of the list that was given.
#[derive(Debug, Clone, Copy)]
pub struct Touch {
    /// From the triangle to the convex shape.
    pub normal: Vec3,
    pub part: Part,
    /// A face of the hull lies flat on the triangle.
    pub flat: bool,
    /// Two edges are nearer to each other than any of the points.
    pub closer: bool,
    /// The two are known to be at least this far apart.
    pub apart: f32,
}

impl Touch {
    pub(super) fn new(normal: Vec3, part: Part) -> Self {
        Self {
            normal,
            part,
            flat: false,
            closer: false,
            apart: f32::MIN,
        }
    }
}

/// Whether two normals are the same but for two degrees. That is as much as one can be off that has
/// passed the tests of [`super::seams`], where each edge around a corner lets it lean by one.
#[inline]
pub fn level(a: Vec3, b: Vec3) -> bool {
    a.dot(b) >= 1.0 - 2.0 * LEAN * LEAN
}

/// Memory that is kept between calls.
#[derive(Debug)]
pub struct Work {
    polygon: Vec<Corner>,
    cut: Vec<Corner>,
    /// The same for large hulls.
    pub(super) large: Polygon,
    /// How high each corner of the hull is above the triangle.
    heights: [[f32; 8]; MOST_HULL / 8],
    /// Each edge of the triangle along the normal of each face of the hull.
    along: [[[f32; 8]; MOST_HULL / 8]; 3],
}

impl Default for Work {
    fn default() -> Self {
        Self {
            polygon: Vec::new(),
            cut: Vec::new(),
            large: Polygon::default(),
            heights: [[0.0; 8]; MOST_HULL / 8],
            along: [[[0.0; 8]; MOST_HULL / 8]; 3],
        }
    }
}

/// A name for a point that this triangle has something to do with, below those of [`own_corner`].
#[inline]
pub(super) fn name(triangle: u32, what: u32) -> Feature {
    let mixed = (triangle ^ what.wrapping_mul(0x85EB_CA6B)).wrapping_mul(0x9E37_79B1);
    (mixed ^ mixed >> 15) & 0x7FFF_FFFF
}

/// The name of a point where a corner of the convex shape touches. It is the same on each triangle,
/// so that what holds the corner goes with it from one to the next.
#[inline]
pub(super) fn own_corner(corner: usize) -> Feature {
    1 << 31 | corner as u32
}

pub fn is_own_corner(feature: Feature) -> bool {
    feature >> 31 != 0
}

/// The point of a triangle that is closest to `p`, after Ericson, "Real-Time Collision Detection",
/// 5.1.5.
fn closest(&[a, b, c]: &[Vec3; 3], p: Vec3) -> (Vec3, Part) {
    let (ab, ac) = (b - a, c - a);
    let (ap, bp, cp) = (p - a, p - b, p - c);
    let (d1, d2) = (ab.dot(ap), ac.dot(ap));
    if d1 <= 0.0 && d2 <= 0.0 {
        return (a, Part::Corner(0));
    }
    let (d3, d4) = (ab.dot(bp), ac.dot(bp));
    if d3 >= 0.0 && d4 <= d3 {
        return (b, Part::Corner(1));
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        return (a + ab * (d1 / (d1 - d3)), Part::Edge(0));
    }
    let (d5, d6) = (ab.dot(cp), ac.dot(cp));
    if d6 >= 0.0 && d5 <= d6 {
        return (c, Part::Corner(2));
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        return (a + ac * (d2 / (d2 - d6)), Part::Edge(2));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && d4 >= d3 && d5 >= d6 {
        let part = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return (b + (c - b) * part, Part::Edge(1));
    }
    let one = 1.0 / (va + vb + vc);
    (a + ab * (vb * one) + ac * (vc * one), Part::Front)
}

pub fn sphere(t: &Triangle, centre: Vec3, radius: f32, out: &mut Vec<Spot>) -> Option<Touch> {
    let height = t.plane.distance(centre);
    let most = radius + SPECULATIVE;
    if !(0.0..=most).contains(&height) {
        return None;
    }
    let (on, part) = closest(&t.corners, centre);
    let (normal, distance) = if part == Part::Front {
        (t.plane.normal, height)
    } else {
        let apart = centre - on;
        let distance = apart.length();
        if distance > most {
            return None;
        }
        let normal = apart.try_normalize(1e-12).unwrap_or(t.plane.normal);
        (normal, distance)
    };
    out.push(Spot {
        at: centre - normal * radius,
        gap: distance - radius,
        feature: own_corner(0),
        triangle: t.number,
    });
    Some(Touch::new(normal, part))
}

/// Where the triangle and the points of `cloud` are closest, and what of the triangle that is.
fn nearest(t: &Triangle, cloud: &Cloud, ends: &mut Ends, most: f32) -> (Cores, Part) {
    let same = Place::from(&Pose::IDENTITY);
    let found = cores(&Cloud::triangle(t.corners), cloud, &same, ends, most.into());
    (found, Part::between(ends))
}

/// Where the line within a capsule and a triangle are closest.
enum Nearest {
    /// More than what counts apart.
    Far,
    /// Not at all, the line goes through.
    Through,
    At {
        /// On the line.
        at: Vec3,
        normal: Vec3,
        gap: f32,
        part: Part,
    },
}

/// Next to nothing apart they have no direction.
pub(super) const NOTHING: f32 = 1e-5;

/// Knows of a line how high its ends are above the plane of the triangle, and how far out of each edge
/// they are, times the length of the edge.
struct Line {
    ends: [Vec3; 2],
    heights: [f32; 2],
    outside: [[f32; 2]; 3],
}

impl Line {
    #[inline(always)]
    fn new(t: &Triangle, ends: [Vec3; 2]) -> Self {
        Self {
            ends,
            heights: ends.map(|p| t.plane.distance(p)),
            outside: [0, 1, 2].map(|e| {
                let outward = t.edge(e).cross(t.plane.normal);
                ends.map(|p| outward.dot(p - t.corners[e]))
            }),
        }
    }

    /// Whether all of it is quickly seen to be farther away than `most`.
    #[inline(always)]
    fn is_away(&self, t: &Triangle, most: f32) -> bool {
        let past = |e: usize| {
            let least = self.outside[e][0].min(self.outside[e][1]);
            least > 0.0 && least * least > most * most * t.edge(e).length_sq()
        };
        self.heights[0].min(self.heights[1]) > most || past(0) || past(1) || past(2)
    }

    #[inline(always)]
    fn nearest(&self, t: &Triangle, most: f32) -> Nearest {
        let [low, high] = self.heights;
        if low * high <= 0.0 && low != high {
            let part = low / (low - high);
            let within = |o: &[f32; 2]| o[0] + (o[1] - o[0]) * part <= 0.0;
            if self.outside.iter().all(within) {
                return Nearest::Through;
            }
        }
        let mut best = (most * most, None);
        for (end, height) in self.heights.into_iter().enumerate() {
            let within = self.outside.iter().all(|o| o[end] <= 0.0);
            if within && height * height <= best.0 {
                let up = t.plane.normal * height;
                best = (height * height, Some((self.ends[end], up, Part::Front)));
            }
        }
        for e in 0..3 {
            let (on, at, along) =
                closest_of_lines([t.corners[e], t.corners[(e + 1) % 3]], self.ends);
            let apart = at - on;
            if apart.length_sq() < best.0 {
                let part = if along <= 0.0 {
                    Part::Corner(e)
                } else if along >= 1.0 {
                    Part::Corner((e + 1) % 3)
                } else {
                    Part::Edge(e)
                };
                best = (apart.length_sq(), Some((at, apart, part)));
            }
        }
        let gap = best.0.sqrt();
        match best.1 {
            None => Nearest::Far,
            Some(_) if gap <= NOTHING => Nearest::Through,
            Some((at, apart, part)) => Nearest::At {
                at,
                normal: apart * (1.0 / gap),
                gap,
                part,
            },
        }
    }

    /// Adds the ends over the triangle that are within reach along `normal`, which is that of the place
    /// where the line is closest, `known`. Held only there it would tip until an end is in the ground.
    #[inline(always)]
    fn add_ends(
        &self,
        t: &Triangle,
        normal: Vec3,
        known: Option<Vec3>,
        radius: f32,
        out: &mut Vec<Spot>,
    ) {
        let leans = t.plane.normal.dot(normal);
        if leans < 0.2 {
            return;
        }
        let long = (self.ends[1] - self.ends[0]).length_sq();
        for (i, (end, height)) in self.ends.into_iter().zip(self.heights).enumerate() {
            let far = height / leans;
            let gap = far - radius;
            let new =
                known.is_none_or(|at| (end - at).length_sq() > (SLOP * SLOP).min(0.25 * long));
            if !new || height < 0.0 {
                continue;
            }
            // Straight along the normal it meets the triangle, not one of those beside it.
            let over = (0..3).all(|e| {
                let outward = t.edge(e).cross(t.plane.normal);
                self.outside[e][i] <= far * outward.dot(normal)
            });
            if over {
                out.push(Spot {
                    at: end - normal * radius,
                    gap,
                    feature: own_corner(i),
                    triangle: t.number,
                });
            }
        }
    }
}

/// The points of two lines that are closest, and how far along the first that is, from 0 to 1. After
/// Ericson, "Real-Time Collision Detection", 5.1.9. The first line has a length.
#[inline(always)]
fn closest_of_lines(one: [Vec3; 2], two: [Vec3; 2]) -> (Vec3, Vec3, f32) {
    let (a, b, r) = (one[1] - one[0], two[1] - two[0], one[0] - two[0]);
    let (aa, bb, br) = (a.length_sq(), b.length_sq(), b.dot(r));
    let ar = a.dot(r);
    let to_unit = |v: f32| v.clamp(0.0, 1.0);
    if bb <= 0.0 {
        let s = to_unit(-ar / aa);
        return (one[0] + a * s, two[0], s);
    }
    let ab = a.dot(b);
    let under = aa * bb - ab * ab;
    let s = if under > 0.0 {
        to_unit((ab * br - ar * bb) / under)
    } else {
        0.0
    };
    let t = ab * s + br;
    let (s, t) = if t < 0.0 {
        (to_unit(-ar / aa), 0.0)
    } else if t > bb {
        (to_unit((ab - ar) / aa), 1.0)
    } else {
        (s, t / bb)
    };
    (one[0] + a * s, two[0] + b * t, s)
}

pub fn capsule(t: &Triangle, ends: [Vec3; 2], radius: f32, out: &mut Vec<Spot>) -> Option<Touch> {
    let line = Line::new(t, ends);
    let most = radius + SPECULATIVE;
    let [one, two] = line.heights;
    if (one + two < 0.0 && !t.in_front) || line.is_away(t, most) {
        return None;
    }
    let begin = out.len();
    let least = |out: &[Spot]| out[begin..].iter().fold(f32::MAX, |m, s| m.min(s.gap));
    let front = capsule_on_front(t, ends, radius, out);
    if one + two < 0.0 {
        // What is nearest would push it on to the other side.
        return front;
    }
    // Nothing of the line is nearer to the triangle than its lower end is to the plane.
    let lowest = one.min(two);
    if front.is_some() && lowest > NOTHING && least(out) < lowest - radius + 0.1 * SLOP {
        return front;
    }
    match line.nearest(t, most) {
        Nearest::Far => {
            out.truncate(begin);
            return None;
        }
        Nearest::At {
            at,
            normal,
            gap,
            part,
        } => {
            let gap = gap - radius;
            // Two points hold better than one, unless the nearest place is somewhere else.
            if front.is_some() && t.plane.normal.dot(normal) > 0.2 && least(out) < gap + 0.1 * SLOP
            {
                return front;
            }
            out.truncate(begin);
            out.push(Spot {
                at: at - normal * radius,
                gap,
                feature: name(t.number, 0),
                triangle: t.number,
            });
            line.add_ends(t, normal, Some(at), radius, out);
            return Some(Touch::new(normal, part));
        }
        Nearest::Through => {}
    }

    // Its line goes through the triangle.
    if let Some((edge, normal, gap)) = capsule_edge(t, ends)
        && (front.is_none() || gap - radius > least(out) + SLOP)
    {
        let along = [t.edge(edge), ends[1] - ends[0]];
        let from = [t.corners[edge], ends[0]];
        if let Some([_, on]) = crossing(from, along) {
            out.truncate(begin);
            out.push(Spot {
                at: on - normal * radius,
                gap: gap - radius,
                feature: name(t.number, 1 + edge as u32),
                triangle: t.number,
            });
            let part = Part::Edge(edge);
            return Some(Touch::new(normal, part));
        }
    }
    front
}

/// The part of the capsule above the triangle, with the triangle's normal.
pub fn capsule_on_front(
    t: &Triangle,
    ends: [Vec3; 2],
    radius: f32,
    out: &mut Vec<Spot>,
) -> Option<Touch> {
    let normal = t.plane.normal;
    let mut points = ends.map(|p| (p, None));
    for e in 0..3 {
        let outward = t.edge(e).cross(normal);
        let outside = points.map(|(p, _)| outward.dot(p - t.corners[e]));
        if outside[0] > 0.0 && outside[1] > 0.0 {
            return None;
        }
        for i in 0..2 {
            if outside[i] > 0.0 {
                let part = outside[i] / (outside[i] - outside[1 - i]);
                let (p, q) = (points[i].0, points[1 - i].0);
                points[i] = (p + (q - p) * part, Some(e));
            }
        }
    }
    let gaps = points.map(|(p, _)| t.plane.distance(p) - radius);
    if gaps[0] > SPECULATIVE && gaps[1] > SPECULATIVE {
        return None;
    }
    for (i, ((p, cut), gap)) in points.into_iter().zip(gaps).enumerate() {
        out.push(Spot {
            at: p - normal * radius,
            gap,
            feature: match cut {
                None => own_corner(i),
                Some(e) => name(t.number, 4 + (2 * e + i) as u32),
            },
            triangle: t.number,
        });
    }
    Some(Touch::new(normal, Part::Front))
}

/// The ends of the capsule above the triangle, each as if it were a ball.
pub fn capsule_ends(
    t: &Triangle,
    ends: [Vec3; 2],
    radius: f32,
    out: &mut Vec<Spot>,
) -> Option<Touch> {
    let line = Line::new(t, ends);
    let begin = out.len();
    line.add_ends(t, t.plane.normal, None, radius, out);
    (out.len() > begin).then(|| Touch::new(t.plane.normal, Part::Front))
}

/// The edge of the triangle that a line inside of it gets past soonest, the way out and how far
/// the line is out already.
fn capsule_edge(t: &Triangle, ends: [Vec3; 2]) -> Option<(usize, Vec3, f32)> {
    let along = ends[1] - ends[0];
    let up = along.dot(t.plane.normal);
    let mut best: Option<(usize, Vec3, f32)> = None;
    for e in 0..3 {
        // As if there were a face without height along the edge.
        let side = t.edge(e).cross(t.plane.normal).normalize();
        let out = along.dot(side);
        if up * up + out * out < PARALLEL_EDGES * PARALLEL_EDGES * along.length_sq() {
            continue;
        }
        let axis = if up * out <= 0.0 {
            side + (t.plane.normal - side) * (out / (out - up))
        } else {
            side + (-t.plane.normal - side) * (out / (out + up))
        };
        let normal = axis.normalize();
        let gap = normal.dot(ends[0] - t.corners[e]);
        if best.is_none_or(|(_, _, most)| gap > most) {
            best = Some((e, normal, gap));
        }
    }
    best
}

/// Where two lines pass each other, if both do so between their ends.
fn crossing(from: [Vec3; 2], along: [Vec3; 2]) -> Option<[Vec3; 2]> {
    let r = from[0] - from[1];
    let (aa, ab, bb) = (
        along[0].length_sq(),
        along[0].dot(along[1]),
        along[1].length_sq(),
    );
    let (ar, br) = (along[0].dot(r), along[1].dot(r));
    let under = aa * bb - ab * ab;
    if under <= 0.0 {
        return None;
    }
    let s = (ab * br - ar * bb) / under;
    let t = (aa * br - ab * ar) / under;
    let inside = (0.0..=1.0).contains(&s) && (0.0..=1.0).contains(&t);
    inside.then(|| [from[0] + along[0] * s, from[1] + along[1] * t])
}

/// One way to keep the two apart.
#[derive(Debug, Clone, Copy)]
struct Axis {
    kind: AxisKind,
    normal: Vec3,
    gap: f32,
    /// Of the triangle and of the hull: what [`Cache::Axis`] says.
    a: usize,
    b: usize,
}

fn remember(cache: &mut Cache, axis: &Axis, gap: f32) {
    *cache = Cache::Axis {
        kind: axis.kind,
        a: axis.a as u8,
        b: axis.b as u8,
        gap,
        lowest: axis.gap,
    };
}

/// Fills [`Work::heights`] and returns the lowest corner with its height.
#[inline(always)]
fn lowest<W: Wide>(plane: &Plane, hull: &Hull, work: &mut Work) -> (usize, f32) {
    let normal = Wide3::<W>::all(plane.normal);
    let offset = W::all(plane.offset);
    let mut least = W::all(f32::MAX);
    for (block, heights) in hull.wide_corners.iter().zip(&mut work.heights) {
        let corners = Wide3::<W>::from_arrays(block);
        let height = corners.dot(normal).sub(offset);
        least = least.min(height);
        *heights = height.to_array();
    }
    let least = least.to_array().into_iter().fold(f32::MAX, f32::min);
    let heights = work.heights.as_flattened();
    let corner = heights.iter().position(|&h| h == least).unwrap_or(0);
    (corner.min(hull.corners.len() - 1), least)
}

/// The face of the hull that the triangle is farthest above, and [`Work::along`].
#[inline(always)]
fn hull_face<W: Wide>(t: &Triangle, hull: &Hull, work: &mut Work) -> Axis {
    // Written out: `map` may become a function that lacks the wide instructions.
    let edges = [
        Wide3::<W>::all(t.edge(0)),
        Wide3::<W>::all(t.edge(1)),
        Wide3::<W>::all(t.edge(2)),
    ];
    let first = Wide3::<W>::all(t.corners[0]);
    let (mut face, mut most) = (0, f32::MIN);
    let count = hull.planes.len();
    for (block, planes) in hull.wide_planes.iter().enumerate() {
        let [x, y, z, offsets] = *planes;
        let normals = Wide3::new(W::from_array(x), W::from_array(y), W::from_array(z));
        let offsets = W::from_array(offsets);
        let along = [
            normals.dot(edges[0]),
            normals.dot(edges[1]),
            normals.dot(edges[2]),
        ];
        for (all, along) in work.along.iter_mut().zip(along) {
            all[block] = along.to_array();
        }
        let at = 8 * block;
        let first = normals.dot(first).sub(offsets);
        let least = first.min(first.add(along[0])).min(first.sub(along[2]));
        for (i, gap) in least.to_array().into_iter().enumerate() {
            if gap > most && at + i < count {
                (face, most) = (at + i, gap);
            }
        }
    }
    Axis {
        kind: AxisKind::FaceB,
        normal: -hull.planes[face].normal,
        gap: most,
        a: 0,
        b: face,
    }
}

/// The pair of edges that keeps them farthest apart, from what [`lowest`] and [`hull_face`] left in
/// [`Work`].
#[inline(always)]
fn edges(t: &Triangle, hull: &Hull, work: &Work) -> Option<Axis> {
    let heights = work.heights.as_flattened();
    let long = [
        t.edge(0).length_sq(),
        t.edge(1).length_sq(),
        t.edge(2).length_sq(),
    ];
    let mut best: Option<Axis> = None;
    for (i, pair) in hull.edges.as_chunks::<2>().0.iter().enumerate() {
        let (from, to) = (pair[0].from as usize, pair[1].from as usize);
        let up = heights[to] - heights[from];
        let faces = [pair[0].face as usize, pair[1].face as usize];
        for e in 0..3 {
            let along = work.along[e].as_flattened();
            let (c, d) = (along[faces[0]], along[faces[1]]);
            // Whether the two edges make a face of the shape that is the difference of both, and
            // whether they are not so parallel that rounding decides.
            let least = PARALLEL_EDGES * PARALLEL_EDGES * long[e];
            if c * d >= 0.0 || c * up <= 0.0 || (c * c).max(d * d) < least {
                continue;
            }
            let normal = between_faces(hull, faces, c, d);
            let gap = normal.dot(hull.corners[from] - t.corners[e]);
            if best.is_none_or(|best| gap > best.gap) {
                best = Some(Axis {
                    kind: AxisKind::Edges,
                    normal,
                    gap,
                    a: e,
                    b: 2 * i,
                });
            }
        }
    }
    best
}

/// Square to an edge that rises by `c` and `d` along the normals of two faces that meet, and into
/// the hull.
#[inline(always)]
fn between_faces(hull: &Hull, faces: [usize; 2], c: f32, d: f32) -> Vec3 {
    let (first, second) = (hull.planes[faces[0]].normal, hull.planes[faces[1]].normal);
    -(first + (second - first) * (c / (c - d))).normalize()
}

/// A corner of the polygon that is left. It lies between two edges, and their numbers name it: up
/// to 127 of the hull, from 128 on of the triangle.
#[derive(Debug, Clone, Copy)]
struct Corner {
    at: Vec3,
    gap: f32,
    into: u8,
    away: u8,
}

const OF_TRIANGLE: u8 = 128;

/// Cuts off what is outside of the plane through `start` with the normal `outward`, which need not
/// have the length one. `side` is the name of the edge that does it.
#[inline(always)]
fn cut(work: &mut Work, base: &Plane, start: Vec3, outward: Vec3, side: u8) {
    work.cut.clear();
    let Some(&last) = work.polygon.last() else {
        return;
    };
    let outside = |c: &Corner| outward.dot(c.at - start);
    let (mut last, mut last_out) = (last, outside(&last));
    for this in &work.polygon {
        let this_out = outside(this);
        if (last_out > 0.0) != (this_out > 0.0) {
            let at = last.at + (this.at - last.at) * (last_out / (last_out - this_out));
            let leaves = this_out > 0.0;
            work.cut.push(Corner {
                at,
                gap: base.distance(at),
                into: if leaves { this.into } else { side },
                away: if leaves { side } else { this.into },
            });
        }
        if this_out <= 0.0 {
            work.cut.push(*this);
        }
        (last, last_out) = (*this, this_out);
    }
    std::mem::swap(&mut work.polygon, &mut work.cut);
}

/// The part of the hull above the triangle, with the triangle's normal. Returns the smallest gap,
/// and whether the hull lies flat on it.
#[inline(always)]
fn on_front(
    t: &Triangle,
    hull: &Hull,
    corner: usize,
    work: &mut Work,
    out: &mut Vec<Spot>,
) -> Option<(f32, bool)> {
    let face = opposite_face(hull, t.plane.normal, corner);
    let first = hull.faces[face];
    work.polygon.clear();
    let mut edge = first;
    loop {
        let next = hull.edges[edge as usize].next;
        let corner = hull.edges[next as usize].from as usize;
        work.polygon.push(Corner {
            at: hull.corners[corner],
            gap: work.heights.as_flattened()[corner],
            into: edge,
            away: next,
        });
        edge = next;
        if edge == first {
            break;
        }
    }
    for e in 0..3 {
        let outward = t.edge(e).cross(t.plane.normal);
        cut(work, &t.plane, t.corners[e], outward, OF_TRIANGLE + e as u8);
    }
    let least = points(t, hull, None, work, out)?;
    Some((least, level(-hull.planes[face].normal, t.plane.normal)))
}

/// The part of the triangle below a face of the hull, with the normal of that face.
#[inline(always)]
fn on_hull_face(
    t: &Triangle,
    hull: &Hull,
    face: usize,
    work: &mut Work,
    out: &mut Vec<Spot>,
) -> Option<f32> {
    let base = hull.planes[face];
    work.polygon.clear();
    for (i, before) in [2, 0, 1].into_iter().enumerate() {
        work.polygon.push(Corner {
            at: t.corners[i],
            gap: base.distance(t.corners[i]),
            into: OF_TRIANGLE + before,
            away: OF_TRIANGLE + i as u8,
        });
    }
    let first = hull.faces[face];
    let mut edge = first;
    loop {
        let (from, to) = hull.ends(edge as usize);
        cut(work, &base, from, (to - from).cross(base.normal), edge);
        if work.polygon.len() < 3 {
            return None;
        }
        edge = hull.edges[edge as usize].next;
        if edge == first {
            break;
        }
    }
    points(t, hull, Some(&base), work, out)
}

/// Adds the corners that are left if one of them is near enough. `base` is the face of the hull that
/// they have been measured from, unless it was the triangle.
#[inline(always)]
fn points(
    t: &Triangle,
    hull: &Hull,
    base: Option<&Plane>,
    work: &Work,
    out: &mut Vec<Spot>,
) -> Option<f32> {
    let least = work.polygon.iter().fold(f32::MAX, |m, c| m.min(c.gap));
    if least >= SPECULATIVE {
        return None;
    }
    out.extend(work.polygon.iter().map(|corner| {
        let (into, away) = (corner.into, corner.away);
        Spot {
            at: base.map_or(corner.at, |base| corner.at - base.normal * corner.gap),
            gap: corner.gap,
            feature: if into < OF_TRIANGLE && away < OF_TRIANGLE {
                own_corner(hull.edges[away as usize].from.into())
            } else {
                name(t.number, 16 + (u32::from(into) << 8 | u32::from(away)))
            },
            triangle: t.number,
        }
    }));
    Some(least)
}

/// Where the two edges of an axis pass each other.
fn edge_point(t: &Triangle, hull: &Hull, axis: &Axis, out: &mut Vec<Spot>) -> bool {
    let (from, to) = hull.ends(axis.b);
    let Some([_, at]) = crossing([t.corners[axis.a], from], [t.edge(axis.a), to - from]) else {
        return false;
    };
    out.push(Spot {
        at,
        gap: axis.gap,
        feature: name(t.number, 1 << 17 | (axis.a as u32) << 8 | axis.b as u32),
        triangle: t.number,
    });
    true
}

/// Whether the axis of the last step still says all: that they are apart, or how they touch.
#[inline(always)]
fn again<W: Wide>(
    t: &Triangle,
    hull: &Hull,
    (kind, a, b): (AxisKind, usize, usize),
    (was, before): (f32, f32),
    work: &mut Work,
    out: &mut Vec<Spot>,
) -> Option<Option<Touch>> {
    let steady = |least: Option<f32>| least.is_some_and(|least| (least - was).abs() < SLOP);
    match kind {
        AxisKind::FaceA => {
            let (corner, gap) = lowest::<W>(&t.plane, hull, work);
            if gap > SPECULATIVE {
                return Some(None);
            }
            let (least, flat) = on_front(t, hull, corner, work, out)?;
            // What slides over slopes has corners below the plane of a triangle all the time, but these
            // are over the next one. Only one that goes down shows that it tips over an edge.
            let tips = gap < least - BESIDE && gap < before - SLOP;
            (steady(Some(least)) && !tips).then_some(Some(Touch {
                flat,
                apart: gap,
                ..Touch::new(t.plane.normal, Part::Front)
            }))
        }
        AxisKind::FaceB => {
            let plane = hull.planes.get(b)?;
            let [p, q, r] = t.corners;
            let gap = plane
                .distance(p)
                .min(plane.distance(q))
                .min(plane.distance(r));
            if gap > SPECULATIVE {
                return Some(None);
            }
            // Deep inside it may have come closer to another way out.
            (gap >= -2.0 * SLOP && steady(on_hull_face(t, hull, b, work, out))).then(|| {
                Some(Touch {
                    apart: gap,
                    ..Touch::new(-plane.normal, Part::HullFace)
                })
            })
        }
        // Only to tell that they are apart. Around an edge a hull can turn through the triangle
        // without getting any nearer to it.
        AxisKind::Edges => {
            let pair = [hull.edges.get(b)?, hull.edges.get(b + 1)?];
            let (from, to) = hull.ends(b);
            let faces = [pair[0].face as usize, pair[1].face as usize];
            let along = t.edge(a);
            let c = hull.planes[faces[0]].normal.dot(along);
            let d = hull.planes[faces[1]].normal.dot(along);
            let up = t.plane.normal.dot(to - from);
            let least = PARALLEL_EDGES * PARALLEL_EDGES * along.length_sq();
            if c * d >= 0.0 || c * up <= 0.0 || (c * c).max(d * d) < least {
                return None;
            }
            let normal = between_faces(hull, faces, c, d);
            (normal.dot(from - t.corners[a]) > SPECULATIVE).then_some(None)
        }
    }
}

/// Whether a shape with its middle there is behind the triangle, so that this has nothing to do with it.
#[inline(always)]
pub(super) fn is_behind(t: &Triangle, middle: Vec3, cache: &mut Cache) -> bool {
    if t.in_front {
        return false;
    }
    let above = t.plane.distance(middle);
    // On waves it must not go back and forth.
    if let Cache::Behind { gap } = *cache
        && (gap - above).abs() < SLOP
    {
        return true;
    }
    if above < -SLOP {
        *cache = Cache::Behind { gap: above };
        return true;
    }
    false
}

#[inline(always)]
pub fn hull<W: Wide>(
    t: &Triangle,
    hull: &Hull,
    cache: &mut Cache,
    work: &mut Work,
    out: &mut Vec<Spot>,
) -> Option<Touch> {
    if is_behind(t, hull.centre, cache) {
        return None;
    }
    let begin = out.len();
    if let Cache::Axis {
        kind,
        a,
        b,
        gap,
        lowest,
    } = *cache
    {
        let axis = (kind, a as usize, b as usize);
        if let Some(found) = again::<W>(t, hull, axis, (gap, lowest), work, out) {
            return found;
        }
        out.truncate(begin);
    }
    *cache = Cache::Nothing;

    let (corner, gap) = lowest::<W>(&t.plane, hull, work);
    let front = Axis {
        kind: AxisKind::FaceA,
        normal: t.plane.normal,
        gap,
        a: 0,
        b: corner,
    };
    if front.gap > SPECULATIVE {
        remember(cache, &front, front.gap);
        return None;
    }
    let side = hull_face::<W>(t, hull, work);
    if side.gap > SPECULATIVE {
        remember(cache, &side, side.gap);
        return None;
    }
    let edges = edges(t, hull, work);
    if let Some(edges) = edges
        && edges.gap > SPECULATIVE
    {
        remember(cache, &edges, edges.gap);
        return None;
    }

    // A face of the hull that looks up from below would push it down into the ground. And if it lies
    // flat on the triangle that one has the normal, or whatever slides over many small ones would
    // get a push from each of them by as much as it leans.
    let pushes_down = side.normal.dot(t.plane.normal) < -0.25;
    let flat = level(side.normal, t.plane.normal);
    let face = if side.gap >= front.gap && !pushes_down && !flat {
        side
    } else {
        front
    };
    let part = match face.kind {
        AxisKind::FaceB => Part::HullFace,
        _ => Part::Front,
    };
    let mut flat = false;
    let least = match part {
        Part::HullFace => on_hull_face(t, hull, side.b, work, out),
        _ => on_front(t, hull, corner, work, out).map(|(least, is_flat)| {
            flat = is_flat;
            least
        }),
    };
    if let Some(least) = least {
        remember(cache, &face, least);
    }
    if let Some(edges) = edges {
        // An edge that crosses the face of the hull slantwise has the better normal.
        let crosses = part == Part::HullFace
            && least.is_some_and(|least| edges.gap > least)
            && side.normal.dot(t.edge(edges.a).normalize()).abs() > 0.1;
        let better = match least {
            None => edges.gap > front.gap.max(side.gap),
            Some(least) => out.len() == begin + 1 && edges.gap > least + SLOP,
        };
        if crosses || better {
            let count = out.len();
            if edge_point(t, hull, &edges, out) {
                out.drain(begin..count);
                *cache = Cache::Nothing;
                return Some(Touch::new(edges.normal, Part::Edge(edges.a)));
            }
        }
    }
    if let Some(least) = least {
        let closer = edges.is_some_and(|e| e.gap > 0.0 && e.gap < least - 0.1 * SLOP);
        if closer {
            *cache = Cache::Nothing;
        }
        return Some(Touch {
            flat,
            closer,
            apart: front.gap.max(side.gap),
            ..Touch::new(face.normal, part)
        });
    }
    // Near each other, but not above each other: a corner past an edge, for instance.
    hull_nearest(t, &Cloud::hull(hull), out)
}

/// The part of the hull above the triangle, whatever way is the shortest.
#[inline(always)]
pub fn hull_on_front<W: Wide>(
    t: &Triangle,
    hull: &Hull,
    cache: &mut Cache,
    work: &mut Work,
    out: &mut Vec<Spot>,
) -> Option<Touch> {
    let (corner, gap) = lowest::<W>(&t.plane, hull, work);
    let (least, flat) = on_front(t, hull, corner, work, out)?;
    let axis = Axis {
        kind: AxisKind::FaceA,
        normal: t.plane.normal,
        gap,
        a: 0,
        b: corner,
    };
    remember(cache, &axis, least);
    Some(Touch {
        flat,
        apart: gap,
        ..Touch::new(t.plane.normal, Part::Front)
    })
}

/// The closest points of the two as long as they are apart. Then nothing says better which way the
/// surface can push.
pub fn hull_nearest(t: &Triangle, hull: &Cloud, out: &mut Vec<Spot>) -> Option<Touch> {
    let (found, part) = nearest(t, hull, &mut Ends::default(), SPECULATIVE);
    // Next to nothing apart they have no direction.
    if found.gap < NOTHING.into() || found.gap > SPECULATIVE.into() {
        return None;
    }
    out.push(Spot {
        at: found.b.into(),
        gap: found.gap as f32,
        feature: name(t.number, 0),
        triangle: t.number,
    });
    Some(Touch {
        apart: found.gap as f32,
        ..Touch::new(found.normal.into(), part)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::tests::Dice;

    /// What is written out for lines says the same as the search for any two shapes.
    #[test]
    fn a_line_and_a_triangle_are_as_far_apart_as_any_two_shapes() {
        let mut dice = Dice::new(31);
        for i in 0..50_000 {
            let corners = [0; 3].map(|_| dice.vec(1.0));
            let normal = (corners[1] - corners[0]).cross(corners[2] - corners[0]);
            if normal.length() < 0.05 {
                continue;
            }
            let normal = normal.normalize();
            let offset = normal.dot(corners[0]);
            let t = Triangle {
                in_front: false,
                number: 0,
                here: 0,
                corners,
                plane: Plane { normal, offset },
            };
            let first = dice.vec(1.5);
            // Some along an edge, some without a length, the rest any.
            let ends = match i % 8 {
                0 => [first, first + (corners[1] - corners[0]) * 0.7],
                1 => [first; 2],
                _ => [first, dice.vec(1.5)],
            };
            let cloud = Cloud::line(ends[0], ends[1], 0.0);
            let (known, _) = nearest(&t, &cloud, &mut Ends::default(), 10.0);
            let line = Line::new(&t, ends);
            match line.nearest(&t, 10.0) {
                Nearest::Far => panic!("{t:?} {ends:?} is not that far"),
                Nearest::Through => assert!(known.gap < 1e-4, "{t:?} {ends:?}: {}", known.gap),
                Nearest::At {
                    at, normal, gap, ..
                } => {
                    assert!((f64::from(gap) - known.gap).abs() < 1e-4, "{t:?} {ends:?}");
                    let (on, _) = closest(&t.corners, at);
                    assert!((on + normal * gap - at).length() < 1e-3, "{t:?} {ends:?}");
                    assert!(!line.is_away(&t, gap + 1e-4), "{t:?} {ends:?}");
                }
            }
        }
    }
}
