//! The hull of any points: a quickhull that joins faces that lie in one plane while it grows, after
//! Box3D's `hull.c` (MIT, © Erin Catto), which follows Dirk Gregorius.
//!
//! It starts with four points and always adds the one farthest outside, so that whenever it has to
//! stop because a hull may not have more corners, those that matter most are in. All is done in
//! twice the precision of the points, which leaves little of the trouble that near-flat faces make.
//! What trouble there is leaves out the point that made it.

use foundation::vec::DVec3;

use super::LEAST_THICKNESS;
use crate::math::{Vec3, usable_vec};
use crate::shape::ShapeError;
use crate::tuning::MOST_HULL;

const NOTHING: usize = usize::MAX;

#[derive(Debug, Clone, Copy)]
struct Edge {
    last: usize,
    next: usize,
    twin: usize,
    /// Its first point.
    from: usize,
    face: usize,
}

#[derive(Debug, Clone)]
struct Face {
    /// One of its edges, or [`NOTHING`] once it is gone.
    edge: usize,
    normal: DVec3,
    offset: f64,
    middle: DVec3,
    area: f64,
    /// Points outside of it that are not yet in the hull. Each is with one face only.
    outside: Vec<usize>,
}

impl Face {
    fn is_there(&self) -> bool {
        self.edge != NOTHING
    }

    fn distance(&self, p: DVec3) -> f64 {
        self.normal.dot(p) - self.offset
    }
}

/// The shape cannot take this point, or not with the rounding there is.
struct Stuck;

#[derive(Clone)]
struct Build<'a> {
    points: &'a [DVec3],
    edges: Vec<Edge>,
    faces: Vec<Face>,
    /// Faces whose place, with the three edges made with it, is there to be used again. Only for large hulls:
    /// the order of faces is part of what a small one is.
    free: Vec<usize>,
    /// So many faces, and it is time to look for free ones.
    sweep_at: usize,
    /// Every face that has points outside, and some that had.
    waiting: Vec<usize>,
    /// A point well inside.
    inside: DVec3,
    /// Less than this above a plane is on it.
    flat: f64,
    /// Points nearer than this to the hull count as inside.
    near: f64,
    /// How many points were added. It has no more corners than that.
    corners: usize,
    /// It may not have more corners, faces or edges than this.
    most: usize,
}

/// Corners, and those of each face.
pub type Faces = (Vec<Vec3>, Vec<Vec<usize>>);

/// Corners of the hull of `points`, and those of each of its faces in order, against the clock seen
/// from outside. It has at most `most` corners, faces and edges and keeps the points that matter most.
/// Points outside of it by no more than `near` may be left out.
pub fn build(points: &[Vec3], most: usize, near: f64) -> Result<Faces, ShapeError> {
    if points.iter().any(|p| !usable_vec(*p)) {
        return Err(ShapeError::NotFinite);
    }
    let Some(&first) = points.first() else {
        return Err(ShapeError::TooThin);
    };
    // Small numbers around zero, wherever the shape is.
    let (low, high) = points
        .iter()
        .fold((first, first), |(l, h), &p| (l.min(p), h.max(p)));
    let middle = (DVec3::from(low) + DVec3::from(high)) * 0.5;
    let moved: Vec<DVec3> = points.iter().map(|&p| DVec3::from(p) - middle).collect();

    // The points themselves were rounded where they were, not where they are now.
    let farthest = low.abs().max(high.abs());
    let farthest = f64::from(farthest.x.max(farthest.y).max(farthest.z));
    let flat = 6.0 * f64::from(f32::EPSILON) * farthest;
    let mut build = Build::start(&moved, flat, most)?;
    build.near = build.near.max(near);
    build.grow();
    build.is_thick()?;

    let mut corners = Vec::new();
    let mut number = vec![NOTHING; points.len()];
    let mut faces = Vec::new();
    for face in build.faces.iter().filter(|f| f.is_there()) {
        let around = build.around(face.edge).map(|e| {
            let p = build.edges[e].from;
            if number[p] == NOTHING {
                number[p] = corners.len();
                corners.push(points[p]);
            }
            number[p]
        });
        faces.push(around.collect());
    }
    Ok((corners, faces))
}

impl<'a> Build<'a> {
    /// Four points far from each other.
    fn start(points: &'a [DVec3], flat: f64, most: usize) -> Result<Self, ShapeError> {
        let farthest = |by: &dyn Fn(DVec3) -> f64| {
            let (mut best, mut far) = (0, f64::MIN);
            for (i, &p) in points.iter().enumerate() {
                let d = by(p);
                if d > far {
                    (best, far) = (i, d);
                }
            }
            (best, far)
        };
        // Faces that are nearly flat to each other cannot be told apart any closer: 0.05 mm for a metre.
        let least = 2.0 * f64::from(LEAST_THICKNESS).max(64.0 * flat);
        let (mut a, mut b, mut length) = (0, 0, 0.0);
        for axis in [DVec3::X, DVec3::Y, DVec3::Z] {
            let (low, l) = farthest(&|p| -p.dot(axis));
            let (high, h) = farthest(&|p| p.dot(axis));
            if h + l > length {
                (a, b, length) = (low, high, h + l);
            }
        }
        let along = (points[b] - points[a]).normalize();
        let (mut c, far) = farthest(&|p| (p - points[a]).cross(along).length());
        if length < least || far < least {
            return Err(ShapeError::TooThin);
        }
        let normal = along.cross(points[c] - points[a]).normalize();
        let (d, far) = farthest(&|p| (p - points[a]).dot(normal).abs());
        if far < least {
            return Err(ShapeError::TooThin);
        }
        // The fourth is below the first three.
        if (points[d] - points[a]).dot(normal) > 0.0 {
            (b, c) = (c, b);
        }
        let mut build = Self {
            points,
            edges: Vec::new(),
            faces: Vec::new(),
            free: Vec::new(),
            sweep_at: if most > MOST_HULL { 64 } else { usize::MAX },
            waiting: Vec::new(),
            inside: [a, b, c, d].iter().fold(DVec3::ZERO, |m, &i| m + points[i]) * 0.25,
            flat,
            near: 2.0 * flat,
            corners: 4,
            most,
        };
        let four = [[a, b, c], [d, b, a], [d, c, b], [d, a, c]].map(|t| build.triangle(t));
        for (f, i, g, j) in [
            (0, 0, 1, 1),
            (0, 1, 2, 1),
            (0, 2, 3, 1),
            (1, 0, 2, 2),
            (2, 0, 3, 2),
            (3, 0, 1, 2),
        ] {
            build.link(build.faces[four[f]].edge + i, build.faces[four[g]].edge + j);
        }
        for i in (0..points.len()).filter(|i| ![a, b, c, d].contains(i)) {
            build.give(i, &four);
        }
        Ok(build)
    }

    fn link(&mut self, a: usize, b: usize) {
        self.edges[a].twin = b;
        self.edges[b].twin = a;
    }

    /// A new face. Its three edges follow each other in `edges`.
    fn triangle(&mut self, corners: [usize; 3]) -> usize {
        let face = self.free.pop().unwrap_or(self.faces.len());
        let first = 3 * face;
        let edge = |i: usize| Edge {
            last: first + (i + 2) % 3,
            next: first + (i + 1) % 3,
            twin: NOTHING,
            from: corners[i],
            face,
        };
        let edges = [edge(0), edge(1), edge(2)];
        let [a, b, c] = corners.map(|i| self.points[i]);
        let square = (b - a).cross(c - a);
        let length = square.length();
        let normal = if length > 0.0 {
            square * (1.0 / length)
        } else {
            DVec3::ZERO
        };
        let middle = (a + b + c) * (1.0 / 3.0);
        let new = Face {
            edge: first,
            normal,
            offset: normal.dot(middle),
            middle,
            area: 0.5 * length,
            outside: Vec::new(),
        };
        if face == self.faces.len() {
            self.faces.push(new);
            self.edges.extend(edges);
        } else {
            self.faces[face] = new;
            self.edges[first..first + 3].copy_from_slice(&edges);
        }
        face
    }

    /// Finds the places of faces that are gone and whose edges no other face has taken over.
    fn sweep(&mut self) {
        let mut used = vec![false; self.faces.len()];
        for (f, face) in self.faces.iter().enumerate().filter(|(_, f)| f.is_there()) {
            used[f] = true;
            for e in self.around(face.edge) {
                used[e / 3] = true;
            }
        }
        self.free.clear();
        self.free.extend((0..used.len()).filter(|&f| !used[f]));
        self.sweep_at = self.faces.len() + self.faces.len() / 4;
    }

    /// The edges of a face, beginning with this one.
    fn around(&self, first: usize) -> impl Iterator<Item = usize> + '_ {
        let mut edge = Some(first);
        std::iter::from_fn(move || {
            let e = edge?;
            let next = self.edges[e].next;
            edge = (next != first).then_some(next);
            Some(e)
        })
    }

    /// Leaves a point to the face among `faces` that it is farthest outside of, if any.
    fn give(&mut self, point: usize, faces: &[usize]) {
        let p = self.points[point];
        let (mut best, mut far) = (NOTHING, self.near);
        for &f in faces.iter().filter(|&&f| self.faces[f].is_there()) {
            let d = self.faces[f].distance(p);
            if d > far {
                (best, far) = (f, d);
            }
        }
        if best != NOTHING {
            if self.faces[best].outside.is_empty() {
                self.waiting.push(best);
            }
            self.faces[best].outside.push(point);
        }
    }

    /// Adds points until none is outside or no more fit.
    fn grow(&mut self) {
        // A point that gets stuck is taken back: from a copy the same way is gone once more, up to that point.
        // To make one for each point would take longer than all the rest.
        let (mut before, mut gone, mut copy_at) = (self.clone(), 0, 64);
        loop {
            if self.faces.len() >= copy_at {
                (before, gone, copy_at) = (self.clone(), 0, 2 * self.faces.len());
            }
            let Some((face, point)) = self.take() else {
                return;
            };
            let added = self.add(point, face);
            if added.is_ok() && self.fits() {
                gone += 1;
                continue;
            }
            *self = before;
            for _ in 0..gone {
                if let Some((face, point)) = self.take() {
                    // It went well the first time.
                    let _ = self.add(point, face);
                }
            }
            if added.is_ok() {
                return;
            }
            self.take();
            (before, gone) = (self.clone(), 0);
        }
    }

    /// Takes the point to add next from its face.
    fn take(&mut self) -> Option<(usize, usize)> {
        let (face, place) = self.next()?;
        Some((face, self.faces[face].outside.swap_remove(place)))
    }

    /// The face with the point to add next, and its place there: the one farthest outside of all. If all get
    /// in anyway, it is the farthest of any one face.
    fn next(&mut self) -> Option<(usize, usize)> {
        while self.faces[*self.waiting.last()?].outside.is_empty() {
            self.waiting.pop();
        }
        let faces = match self.most {
            usize::MAX => &self.waiting[self.waiting.len() - 1..],
            _ => &self.waiting,
        };
        let (mut best, mut far) = (None, self.near);
        for &f in faces {
            let one = &self.faces[f];
            for (i, &p) in one.outside.iter().enumerate() {
                let d = one.distance(self.points[p]);
                if d > far {
                    (best, far) = (Some((f, i)), d);
                }
            }
        }
        best
    }

    fn fits(&self) -> bool {
        // A closed surface has less than three edges for each corner, and fewer faces than edges.
        if 3 * self.corners <= self.most {
            return true;
        }
        let faces = self.faces.iter().filter(|f| f.is_there());
        let (count, halves) =
            faces.fold((0, 0), |(n, e), f| (n + 1, e + self.around(f.edge).count()));
        // As a closed surface has two corners more than edges less faces.
        let edges = halves / 2;
        count <= self.most && edges <= self.most && edges + 2 <= self.most + count
    }

    fn add(&mut self, point: usize, seen_from: usize) -> Result<(), Stuck> {
        if self.free.is_empty() && self.faces.len() >= self.sweep_at {
            self.sweep();
        }
        self.corners += 1;
        // Everything that the point sees goes, and new faces join it to the rim of the hole.
        let (mut rim, mut lost) = (Vec::new(), Vec::new());
        let first = self.faces[seen_from].edge;
        self.open(point, first, &mut rim, &mut lost);
        if rim.len() < 3 {
            return Err(Stuck);
        }
        let mut new = Vec::with_capacity(rim.len());
        for &edge in &rim {
            let beyond = self.edges[edge].twin;
            let to = self.edges[beyond].from;
            let face = self.triangle([point, self.edges[edge].from, to]);
            self.link(self.faces[face].edge + 1, beyond);
            new.push(face);
        }
        for (i, &face) in new.iter().enumerate() {
            let last = new[(i + new.len() - 1) % new.len()];
            let (a, b) = (self.faces[last].edge + 2, self.faces[face].edge);
            // The rim must be one closed line.
            if self.edges[a].from != self.edges[self.edges[b].next].from {
                return Err(Stuck);
            }
            self.link(a, b);
        }
        self.join_flat(&new)?;
        for p in lost {
            self.give(p, &new);
        }
        Ok(())
    }

    /// Takes away the face of `first` and those next to it that the point sees. What lies between them
    /// and the rest goes into `rim`, in order.
    fn open(&mut self, point: usize, first: usize, rim: &mut Vec<usize>, lost: &mut Vec<usize>) {
        let face = self.edges[first].face;
        self.faces[face].edge = NOTHING;
        lost.append(&mut self.faces[face].outside);
        let mut edge = first;
        loop {
            let twin = self.edges[edge].twin;
            let beyond = &self.faces[self.edges[twin].face];
            if beyond.is_there() {
                if beyond.distance(self.points[point]) > self.flat {
                    self.open(point, twin, rim, lost);
                } else {
                    rim.push(edge);
                }
            }
            edge = self.edges[edge].next;
            if edge == first {
                return;
            }
        }
    }

    /// Joins new faces with neighbours that they lie in one plane with, or that they make a dent with.
    fn join_flat(&mut self, new: &[usize]) -> Result<(), Stuck> {
        // Looks inwards, so it is too thin to have a plane of its own. It goes to the larger of its neighbours.
        for &f in new {
            let face = &self.faces[f];
            if face.is_there() && face.distance(self.inside) > 0.0 {
                let widest = self
                    .around(face.edge)
                    .max_by(|&a, &b| self.beyond(a).area.total_cmp(&self.beyond(b).area))
                    .ok_or(Stuck)?;
                self.join(widest)?;
            }
        }
        for dents_only in [true, false] {
            for &f in new {
                while self.faces[f].is_there() {
                    let found = self.around(self.faces[f].edge).find(|&e| {
                        let (one, other) = (&self.faces[f], self.beyond(e));
                        let up = one.distance(other.middle).max(other.distance(one.middle));
                        up > if dents_only { self.flat } else { -self.flat }
                    });
                    match found {
                        Some(edge) => self.join(edge)?,
                        None => break,
                    }
                }
            }
        }
        Ok(())
    }

    /// The face on the other side of an edge.
    fn beyond(&self, edge: usize) -> &Face {
        &self.faces[self.edges[self.edges[edge].twin].face]
    }

    /// Makes one face of the two at an edge. The one that the edge belongs to stays.
    fn join(&mut self, edge: usize) -> Result<(), Stuck> {
        let twin = self.edges[edge].twin;
        let (stays, goes) = (self.edges[edge].face, self.edges[twin].face);
        if stays == goes {
            return Err(Stuck);
        }
        // They may share more than this one edge.
        let across = |e: usize| self.edges[self.edges[e].twin].face;
        let (mut before, mut after_twin) = (self.edges[edge].last, self.edges[twin].next);
        while across(before) == goes {
            before = self.edges[before].last;
            after_twin = self.edges[after_twin].next;
            if before == edge {
                return Err(Stuck);
            }
        }
        let (mut after, mut before_twin) = (self.edges[edge].next, self.edges[twin].last);
        while across(after) == goes {
            after = self.edges[after].next;
            before_twin = self.edges[before_twin].last;
            if after == edge {
                return Err(Stuck);
            }
        }
        let mut e = after_twin;
        loop {
            self.edges[e].face = stays;
            if e == before_twin {
                break;
            }
            e = self.edges[e].next;
        }
        self.faces[stays].edge = before;
        self.faces[goes].edge = NOTHING;
        let mut lost = std::mem::take(&mut self.faces[goes].outside);
        let mut changed = vec![stays];
        self.chain(before, after_twin, &mut changed, &mut lost)?;
        self.chain(before_twin, after, &mut changed, &mut lost)?;
        for &f in &changed {
            if self.faces[f].is_there() {
                self.fit_plane(f)?;
                lost.append(&mut self.faces[f].outside);
            }
        }
        for p in lost {
            self.give(p, &changed);
        }
        Ok(())
    }

    /// Lets `next` follow `last` in their face. If both have the same face on the other side, the
    /// corner between them lies in the middle of one long edge and goes.
    fn chain(
        &mut self,
        last: usize,
        next: usize,
        changed: &mut Vec<usize>,
        lost: &mut Vec<usize>,
    ) -> Result<(), Stuck> {
        if last == next {
            return Err(Stuck);
        }
        let (twin, next_twin) = (self.edges[last].twin, self.edges[next].twin);
        let (face, other) = (self.edges[last].face, self.edges[twin].face);
        if other != self.edges[next_twin].face {
            self.edges[last].next = next;
            self.edges[next].last = last;
            return Ok(());
        }
        let after = self.edges[next].next;
        if self.faces[face].edge == next {
            self.faces[face].edge = last;
        }
        self.edges[last].next = after;
        self.edges[after].last = last;
        if self.around(self.faces[other].edge).count() == 3 {
            // A triangle would be left with two edges, so it goes too and its third side takes over.
            let third = self.edges[next_twin].last;
            let new = self.edges[third].twin;
            if self.edges[new].face == face {
                return Err(Stuck);
            }
            self.faces[other].edge = NOTHING;
            lost.append(&mut self.faces[other].outside);
            self.link(last, new);
            changed.push(self.edges[new].face);
        } else {
            // `next_twin` comes before `twin` around the other face.
            let after = self.edges[twin].next;
            self.edges[next_twin].next = after;
            self.edges[after].last = next_twin;
            self.faces[other].edge = next_twin;
            self.link(last, next_twin);
            changed.push(other);
        }
        Ok(())
    }

    /// The plane that fits all corners of a face best.
    fn fit_plane(&mut self, f: usize) -> Result<(), Stuck> {
        let first = self.faces[f].edge;
        let start = self.points[self.edges[first].from];
        let (mut square, mut middle, mut count) = (DVec3::ZERO, DVec3::ZERO, 0.0);
        for e in self.around(first) {
            let a = self.points[self.edges[e].from] - start;
            let b = self.points[self.edges[self.edges[e].next].from] - start;
            square += a.cross(b);
            middle += a;
            count += 1.0;
        }
        let length = square.length();
        if count < 3.0 || length <= 0.0 {
            return Err(Stuck);
        }
        let face = &mut self.faces[f];
        face.normal = square * (1.0 / length);
        face.middle = start + middle * (1.0 / count);
        face.offset = face.normal.dot(face.middle);
        face.area = 0.5 * length;
        Ok(())
    }

    /// An error if all corners are close to one face.
    fn is_thick(&self) -> Result<(), ShapeError> {
        let least = 2.0 * f64::from(LEAST_THICKNESS);
        let there = || self.faces.iter().filter(|f| f.is_there());
        for face in there() {
            let deep = there()
                .flat_map(|f| self.around(f.edge))
                .any(|e| -face.distance(self.points[self.edges[e].from]) >= least * 0.999);
            if !deep {
                return Err(ShapeError::TooThin);
            }
        }
        Ok(())
    }
}
