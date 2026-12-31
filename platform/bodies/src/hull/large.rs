//! Hulls with more corners than [`Hull`] can have, whole.
//!
//! Nothing here looks at all corners or all faces while things move. The corner that lies farthest along
//! some way is found by going from corner to neighbour as long as that is farther, which on a convex shape
//! always ends at the right one, and it begins near it (Jolt and Parry do the same for such shapes). How
//! two of them touch is found in `collide/large.rs`.

use foundation::vec::DVec3;

use super::build::{Faces, build};
use super::{Hull, Plane, weigh};
use crate::math::{Aabb, Mat3, Pose, Vec3, usable_vec};
use crate::shape::{Shape, ShapeError};
use crate::tuning::{MOST_HULL, MOST_LARGE};

/// Faces with more sides are seen as if they had this many when points on them are looked for. The middle of
/// a side of the outline of a disc is then 0.2 % of its radius inside of it.
pub(crate) const MOST_SIDES: usize = 48;

/// Each side of a cube around the hull has so many times so many places from which ways lead out.
const PLACES: usize = 8;

/// One edge of one face.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Side {
    from: u16,
    face: u16,
}

/// Lists of different lengths, one after the other.
#[derive(Debug, Clone, PartialEq)]
struct Lists<T> {
    all: Vec<T>,
    /// Where each begins, and the end of the last.
    begins: Vec<u32>,
}

impl<T> Lists<T> {
    fn new(lists: impl Iterator<Item = impl IntoIterator<Item = T>>) -> Self {
        let (mut all, mut begins) = (Vec::new(), vec![0]);
        for list in lists {
            all.extend(list);
            begins.push(all.len() as u32);
        }
        Self { all, begins }
    }

    /// `count` lists out of what is to go into them, each with the number of its list.
    fn sorted(count: usize, all: &[(u16, T)]) -> Self
    where
        T: Copy + Default,
    {
        let mut begins = vec![0; count + 1];
        for (list, _) in all {
            begins[usize::from(*list) + 1] += 1;
        }
        for i in 0..count {
            begins[i + 1] += begins[i];
        }
        let (mut next, mut sorted) = (begins.clone(), vec![T::default(); all.len()]);
        for &(list, one) in all {
            let place = &mut next[usize::from(list)];
            sorted[*place as usize] = one;
            *place += 1;
        }
        Self {
            all: sorted,
            begins,
        }
    }

    #[inline(always)]
    fn range(&self, i: usize) -> std::ops::Range<usize> {
        self.begins[i] as usize..self.begins[i + 1] as usize
    }

    #[inline(always)]
    fn of(&self, i: usize) -> &[T] {
        &self.all[self.range(i)]
    }
}

/// A convex body with flat faces and up to [`MOST_LARGE`] edges. See [`Hull`] for the small ones, which are
/// quicker.
#[derive(Debug, Clone, PartialEq)]
pub struct Large {
    pub corners: Vec<Vec3>,
    pub planes: Vec<Plane>,
    /// The sides of each face, against the clock seen from outside.
    sides: Lists<Side>,
    /// The corners of each face as [`MOST_SIDES`] says.
    outlines: Lists<u16>,
    /// The sides that start at each corner.
    starts: Lists<u32>,
    /// Corners next to each corner: at the other ends of its edges, and across faces with many sides, where
    /// it would take many steps from one to the next.
    beside: Lists<u16>,
    /// For each place of the cube the corner farthest along the way there.
    near: Vec<u16>,
    pub bounds: Aabb,
    pub volume: f32,
    pub centre: Vec3,
    /// About `centre`, for a density of one.
    pub inertia: Mat3,
    /// Radius of the largest ball around `centre` that fits.
    pub inner: f32,
}

impl Shape {
    /// The smallest convex shape with all of `points` in it: a [`Hull`] if that has room for all corners, or
    /// a [`Large`]. Only with more than [`MOST_LARGE`] edges, which is over 20,000 corners, those are left out
    /// that are next to nothing outside of the rest.
    pub fn hull(points: &[Vec3]) -> Result<Self, ShapeError> {
        let edges = |(corners, faces): &Faces| corners.len() + faces.len() - 2;
        let mut found = build(points, usize::MAX, 0.0)?;
        if edges(&found) <= MOST_HULL {
            return Hull::of(points).map(|hull| Self::Hull(hull.into()));
        }
        let mut near = 1e-6 * f64::from(size(&found.0));
        while edges(&found) > MOST_LARGE {
            found = build(&found.0, usize::MAX, near)?;
            near *= 2.0;
        }
        let (corners, faces) = found;
        Large::from_faces(corners, &faces).map(|hull| Self::Large(hull.into()))
    }
}

impl Large {
    /// From the corners of each face, against the clock seen from outside. Every corner is one of a face.
    fn from_faces(corners: Vec<Vec3>, faces: &[Vec<usize>]) -> Result<Self, ShapeError> {
        let at = |&i: &usize| corners[i];
        let (volume, centre, inertia) = weigh(corners[0], faces.iter().map(|f| f.iter().map(at)))?;
        // Too large for the numbers that it is weighed with.
        if !volume.is_finite() || !inertia.cols.iter().all(|c| c.is_finite()) {
            return Err(ShapeError::NotFinite);
        }
        let planes = faces.iter().map(|face| plane(face.iter().map(at)));
        let planes = planes.collect::<Result<Vec<Plane>, _>>()?;
        let sides = Lists::new(faces.iter().enumerate().map(|(f, around)| {
            around.iter().map(move |&from| Side {
                from: from as u16,
                face: f as u16,
            })
        }));
        let starts = sides.all.iter().enumerate();
        let starts: Vec<(u16, u32)> = starts.map(|(i, side)| (side.from, i as u32)).collect();
        let mut beside: Vec<(u16, u16)> = Vec::with_capacity(starts.len());
        for around in faces {
            let count = around.len();
            for (i, &from) in around.iter().enumerate() {
                let mut add = |to: usize| beside.push((from as u16, around[to % count] as u16));
                add(i + 1);
                let mut step = 2;
                while step <= count / 2 {
                    add(i + step);
                    add(i + count - step);
                    step *= 2;
                }
            }
        }
        let first = corners[0];
        let bounds = Aabb {
            min: corners.iter().fold(first, |m, &p| m.min(p)),
            max: corners.iter().fold(first, |m, &p| m.max(p)),
        };
        let least = |r: f32, p: &Plane| r.min(-p.distance(centre));
        let inner = planes.iter().fold(f32::MAX, least);
        if inner.is_nan() || inner <= 0.0 {
            return Err(ShapeError::TooThin);
        }
        let mut large = Self {
            outlines: Lists::new(faces.iter().map(|face| outline(face, &corners))),
            starts: Lists::sorted(corners.len(), &starts),
            beside: Lists::sorted(corners.len(), &beside),
            corners,
            planes,
            sides,
            near: vec![0; 6 * PLACES * PLACES],
            bounds,
            volume,
            centre,
            inertia,
            inner,
        };
        let mut last = 0;
        for place in 0..large.near.len() {
            last = large.farthest_from(last, way_to(place));
            large.near[place] = last as u16;
        }
        Ok(large)
    }

    /// The same hull stretched by `scale` along its axes, where negative numbers mirror it, and then put
    /// into `pose`. It keeps all its corners and faces.
    pub fn scaled(&self, scale: Vec3, pose: &Pose) -> Result<Self, ShapeError> {
        let corners: Vec<Vec3> = self
            .corners
            .iter()
            .map(|&p| pose.point(p * scale))
            .collect();
        if corners.iter().any(|p| !usable_vec(*p)) {
            return Err(ShapeError::NotFinite);
        }
        let mirrored = scale.x * scale.y * scale.z < 0.0;
        let faces = (0..self.planes.len()).map(|face| {
            let mut around: Vec<usize> =
                self.sides.of(face).iter().map(|s| s.from.into()).collect();
            if mirrored {
                around.reverse();
            }
            around
        });
        Self::from_faces(corners, &faces.collect::<Vec<_>>())
    }

    /// Of however few corners, to compare it with a small one.
    #[cfg(test)]
    pub(crate) fn of(points: &[Vec3]) -> Self {
        let (corners, faces) = build(points, usize::MAX, 0.0).unwrap();
        Self::from_faces(corners, &faces).unwrap()
    }

    /// Both ends of each edge.
    #[cfg(test)]
    pub(crate) fn edges(&self) -> Vec<(Vec3, Vec3)> {
        let mut all = Vec::new();
        for face in 0..self.planes.len() {
            let around = self.sides.of(face);
            for (one, next) in around.iter().zip(around.iter().cycle().skip(1)) {
                if one.from < next.from {
                    let corner = |side: &Side| self.corners[usize::from(side.from)];
                    all.push((corner(one), corner(next)));
                }
            }
        }
        all
    }

    /// The corner that lies farthest along `way`.
    #[inline]
    pub(crate) fn farthest(&self, way: DVec3) -> usize {
        self.farthest_from(self.near[place_of(way)].into(), way)
    }

    #[inline(always)]
    fn farthest_from(&self, mut at: usize, way: DVec3) -> usize {
        let along = |i: usize| DVec3::from(self.corners[i]).dot(way);
        let mut most = along(at);
        loop {
            let last = at;
            for &i in self.beside.of(last) {
                let far = along(i.into());
                if far > most {
                    (at, most) = (i.into(), far);
                }
            }
            if at == last {
                return at;
            }
        }
    }

    /// The corner that lies farthest along `way`.
    #[inline]
    pub fn support(&self, way: Vec3) -> usize {
        self.farthest(way.into())
    }

    /// The face that looks most against `normal`, of those next to the flattest edge at `corner`. See
    /// `opposite_face` in `collide/hulls.rs`.
    pub(crate) fn opposite_face(&self, normal: Vec3, corner: usize) -> usize {
        let from = self.corners[corner];
        let end = |side: usize| {
            let own = self.sides.range(self.sides.all[side].face.into());
            let next = if side + 1 < own.end {
                side + 1
            } else {
                own.start
            };
            usize::from(self.sides.all[next].from)
        };
        // The square of the sine of each slope as a fraction: how far up, over how long.
        let (mut flattest, mut least) = ((0, 0), (f32::MAX, 1.0));
        for &side in self.starts.of(corner) {
            let to = end(side as usize);
            let along = self.corners[to] - from;
            let up = along.dot(normal);
            let slope = (up * up, along.length_sq());
            if slope.0 * least.1 < least.0 * slope.1 {
                (flattest, least) = ((side as usize, to), slope);
            }
        }
        let (side, to) = flattest;
        let one = usize::from(self.sides.all[side].face);
        let back = self.starts.of(to).iter();
        let back = back.map(|&s| s as usize).find(|&s| end(s) == corner);
        let other = back.map_or(one, |s| usize::from(self.sides.all[s].face));
        if self.planes[one].normal.dot(normal) < self.planes[other].normal.dot(normal) {
            one
        } else {
            other
        }
    }

    /// Its outside as triangles, by the numbers of their corners, against the clock seen from outside.
    pub fn triangles(&self) -> Vec<[u32; 3]> {
        let faces = (0..self.planes.len()).map(|face| self.sides.of(face));
        let fan = |around: &[Side]| {
            let of = |i: usize| u32::from(around[i].from);
            (2..around.len())
                .map(|i| [of(0), of(i - 1), of(i)])
                .collect::<Vec<_>>()
        };
        faces.flat_map(fan).collect()
    }

    /// The corners of a face in order, but at most [`MOST_SIDES`] of them.
    #[inline]
    pub(crate) fn outline(&self, face: usize) -> &[u16] {
        self.outlines.of(face)
    }

    /// The box around it where `pose` puts it.
    pub fn bounds_in(&self, pose: &Pose) -> Aabb {
        let ways = pose.turn.to_mat3().transpose().cols;
        let ends = |sign: f32| {
            let [x, y, z] = ways.map(|way| self.corners[self.support(way * sign)].dot(way));
            pose.at + Vec3::new(x, y, z)
        };
        Aabb {
            min: ends(-1.0),
            max: ends(1.0),
        }
    }
}

/// The longest side of the box around these.
fn size(points: &[Vec3]) -> f32 {
    let start = (points[0], points[0]);
    let (min, max) = points.iter().fold(start, |(l, h), &p| (l.min(p), h.max(p)));
    let sides = max - min;
    sides.x.max(sides.y).max(sides.z)
}

/// Fits all corners of a face.
fn plane(around: impl Iterator<Item = Vec3> + Clone) -> Result<Plane, ShapeError> {
    let first = around.clone().next().map(DVec3::from);
    let first = first.ok_or(ShapeError::Broken)?;
    let next = around.clone().cycle().skip(1);
    let (mut square, mut middle, mut count) = (DVec3::ZERO, DVec3::ZERO, 0.0);
    for (a, b) in around.zip(next) {
        square += (DVec3::from(a) - first).cross(DVec3::from(b) - first);
        middle += DVec3::from(a) - first;
        count += 1.0;
    }
    let length = square.length();
    if length.is_nan() || length <= 0.0 {
        return Err(ShapeError::TooThin);
    }
    let normal = square * (1.0 / length);
    Ok(Plane {
        normal: normal.into(),
        offset: normal.dot(first + middle * (1.0 / count)) as f32,
    })
}

/// Those of the corners of a face that are farthest out, all around, if it has more than [`MOST_SIDES`].
fn outline(face: &[usize], corners: &[Vec3]) -> Vec<u16> {
    let mut kept: Vec<u16> = face.iter().map(|&i| i as u16).collect();
    // The one that is missed least goes, again and again: whose triangle with those beside it is smallest.
    let area = |a: u16, b: u16, c: u16| {
        let [a, b, c] = [a, b, c].map(|i| corners[usize::from(i)]);
        (b - a).cross(c - a).length_sq()
    };
    while kept.len() > MOST_SIDES {
        // Every second one at most, and not much more than have to go.
        let count = kept.len();
        let of = |i: usize| {
            area(
                kept[(i + count - 1) % count],
                kept[i],
                kept[(i + 1) % count],
            )
        };
        let mut areas: Vec<(f32, usize)> = (0..count).map(|i| (of(i), i)).collect();
        areas.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        let mut goes = vec![false; count];
        let mut left = count - MOST_SIDES;
        for (_, i) in areas {
            if left > 0 && !goes[(i + count - 1) % count] && !goes[(i + 1) % count] {
                goes[i] = true;
                left -= 1;
            }
        }
        let mut goes = goes.into_iter();
        kept.retain(|_| goes.next() == Some(false));
    }
    kept
}

/// Which place of the cube a way leads through. Any place does if it leads nowhere.
#[inline(always)]
fn place_of(way: DVec3) -> usize {
    let size = way.abs();
    let (side, long, u, v) = if size.x >= size.y && size.x >= size.z {
        (usize::from(way.x < 0.0), size.x, way.y, way.z)
    } else if size.y >= size.z {
        (2 + usize::from(way.y < 0.0), size.y, way.z, way.x)
    } else {
        (4 + usize::from(way.z < 0.0), size.z, way.x, way.y)
    };
    let half = 0.5 * PLACES as f64;
    // What is no number becomes zero.
    let cell = |v: f64| ((v / long * half + half) as usize).min(PLACES - 1);
    (side * PLACES + cell(u)) * PLACES + cell(v)
}

/// Through the middle of a place.
fn way_to(place: usize) -> DVec3 {
    let middle = |i: usize| (i as f64 + 0.5) * 2.0 / PLACES as f64 - 1.0;
    let (side, u, v) = (
        place / (PLACES * PLACES),
        middle(place / PLACES % PLACES),
        middle(place % PLACES),
    );
    let long = if side % 2 == 0 { 1.0 } else { -1.0 };
    match side / 2 {
        0 => DVec3::new(long, u, v),
        1 => DVec3::new(v, long, u),
        _ => DVec3::new(u, v, long),
    }
}
