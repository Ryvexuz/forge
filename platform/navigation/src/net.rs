//! A net of triangles over points in the plane, in which every line that is asked for is an edge
//! and the triangles are otherwise as round as they can be: a constrained Delaunay triangulation.
//!
//! Points are put in one at a time and edges turned until no point lies in the circle around a
//! triangle beside it (Lawson 1977). A line that is not there yet is made by turning the edges
//! that cross it (Sloan 1993). Places are whole numbers and every test is exact, so nothing here
//! can go round in circles or end in a net that is turned inside out.

pub(crate) const NONE: u32 = u32::MAX;

/// Three points, counter-clockwise. Edge `i` runs from corner `i` to the next one.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Tri {
    pub corners: [u32; 3],
    /// What is on the other side of each edge.
    pub beside: [u32; 3],
    /// The line that each edge is part of.
    pub line: [u32; 3],
}

/// The first corners are those of the square around everything.
pub(crate) const AROUND: u32 = 4;

/// What a line would run into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hit {
    Line(u32),
    Point(u32),
}

#[derive(Default)]
pub(crate) struct Net {
    pub points: Vec<[i32; 2]>,
    pub tris: Vec<Tri>,
    /// The triangles that the last call of [`Net::add`] made or changed.
    pub changed: Vec<u32>,
    /// By point: one of its triangles.
    of: Vec<u32>,
    last: u32,
    open: Vec<(u32, u32)>,
    fresh: Vec<(u32, u32)>,
}

/// Twice the area of the triangle: positive if `c` is on the left of the line from `a` to `b`.
pub(crate) fn turn(a: [i32; 2], b: [i32; 2], c: [i32; 2]) -> i64 {
    let across = |i: usize, p: [i32; 2]| i64::from(p[i]) - i64::from(a[i]);
    across(0, b) * across(1, c) - across(1, b) * across(0, c)
}

/// Whether `d` is in the circle around the three others, which run counter-clockwise.
fn in_circle(a: [i32; 2], b: [i32; 2], c: [i32; 2], d: [i32; 2]) -> bool {
    let from = |p: [i32; 2]| [0, 1].map(|i| i64::from(p[i]) - i64::from(d[i]));
    let (a, b, c) = (from(a), from(b), from(c));
    let square = |p: [i64; 2]| i128::from(p[0] * p[0] + p[1] * p[1]);
    let area = |p: [i64; 2], q: [i64; 2]| i128::from(p[0] * q[1] - p[1] * q[0]);
    square(a) * area(b, c) + square(b) * area(c, a) + square(c) * area(a, b) > 0
}

enum Place {
    In(u32),
    Edge(u32, usize),
    Point(u32),
}

impl Net {
    /// Empties the net and spans it over a square.
    pub(crate) fn begin(&mut self, low: [i32; 2], high: [i32; 2]) {
        let (low, high) = (low.map(|v| v - 16), high.map(|v| v + 16));
        self.points.clear();
        self.points
            .extend([low, [high[0], low[1]], high, [low[0], high[1]]]);
        self.of.clear();
        self.of.extend([0, 0, 0, 1]);
        self.tris.clear();
        self.tris.push(Tri {
            corners: [0, 1, 2],
            beside: [NONE, NONE, 1],
            line: [NONE; 3],
        });
        self.tris.push(Tri {
            corners: [0, 2, 3],
            beside: [0, NONE, NONE],
            line: [NONE; 3],
        });
        self.last = 0;
    }

    fn at(&self, point: u32) -> [i32; 2] {
        self.points[point as usize]
    }

    fn turn(&self, a: u32, b: u32, c: u32) -> i64 {
        turn(self.at(a), self.at(b), self.at(c))
    }

    fn locate(&self, at: [i32; 2]) -> Place {
        let mut tri = self.last;
        // The walk always arrives where no lines are in the net; with them it nearly always does.
        for _ in 0..self.tris.len() * 2 + 8 {
            match self.look(tri, at) {
                Ok(place) => return place,
                Err(NONE) => break,
                Err(next) => tri = next,
            }
        }
        let all = 0..self.tris.len() as u32;
        let found = all.into_iter().find_map(|tri| self.look(tri, at).ok());
        found.unwrap_or(Place::Point(0))
    }

    fn look(&self, tri: u32, at: [i32; 2]) -> Result<Place, u32> {
        let Tri {
            corners, beside, ..
        } = self.tris[tri as usize];
        let mut on = 3;
        let mut both = 3;
        for i in 0..3 {
            let side = turn(self.at(corners[i]), self.at(corners[(i + 1) % 3]), at);
            if side < 0 {
                return Err(beside[i]);
            }
            if side == 0 {
                (both, on) = (on, i);
            }
        }
        Ok(match (both, on) {
            (3, 3) => Place::In(tri),
            (3, edge) => Place::Edge(tri, edge),
            // On two edges: their common corner.
            (0, 1) => Place::Point(corners[1]),
            (1, 2) => Place::Point(corners[2]),
            _ => Place::Point(corners[0]),
        })
    }

    /// Which edge of `tri` begins at `from`.
    fn edge_from(&self, tri: u32, from: u32) -> usize {
        let corners = &self.tris[tri as usize].corners;
        corners
            .iter()
            .position(|&corner| corner == from)
            .unwrap_or(0)
    }

    fn put(&mut self, index: u32, tri: Tri) {
        for corner in tri.corners {
            self.of[corner as usize] = index;
        }
        for i in 0..3 {
            let beside = tri.beside[i];
            if beside != NONE {
                let edge = self.edge_from(beside, tri.corners[(i + 1) % 3]);
                self.tris[beside as usize].beside[edge] = index;
            }
        }
        self.tris[index as usize] = tri;
    }

    /// Puts a point into the net. The one that is there already, if there is one.
    pub(crate) fn add(&mut self, at: [i32; 2]) -> u32 {
        self.changed.clear();
        let place = self.locate(at);
        if let Place::Point(point) = place {
            return point;
        }
        let point = self.points.len() as u32;
        self.points.push(at);
        self.of.push(NONE);
        self.open.clear();
        let count = self.tris.len() as u32;
        let empty = Tri {
            corners: [point; 3],
            beside: [NONE; 3],
            line: [NONE; 3],
        };
        match place {
            Place::In(tri) => {
                let old = self.tris[tri as usize];
                let new = [tri, count, count + 1];
                self.tris.extend([empty; 2]);
                self.fan(&old, 0, new, point);
                for i in 0..3 {
                    self.of[old.corners[i] as usize] = new[i];
                }
                self.of[point as usize] = tri;
            }
            Place::Edge(tri, edge) => {
                let old = self.tris[tri as usize];
                let other = old.beside[edge];
                let (a, b) = (old.corners[edge], old.corners[(edge + 1) % 3]);
                let c = old.corners[(edge + 2) % 3];
                let line = old.line[edge];
                self.tris.extend([empty; 2]);
                let (one, two) = (count, count + 1);
                // The part at `a` stays, that at `b` is new, on both sides.
                let first = Tri {
                    corners: [point, c, a],
                    beside: [one, old.beside[(edge + 2) % 3], NONE],
                    line: [NONE, old.line[(edge + 2) % 3], line],
                };
                let second = Tri {
                    corners: [point, b, c],
                    beside: [NONE, old.beside[(edge + 1) % 3], tri],
                    line: [line, old.line[(edge + 1) % 3], NONE],
                };
                let behind = (other != NONE).then(|| {
                    let old = self.tris[other as usize];
                    let edge = self.edge_from(other, b);
                    (old, edge)
                });
                self.tris[tri as usize] = empty;
                self.put_outer(tri, first);
                self.put_outer(one, second);
                self.open.push((tri, point));
                self.open.push((one, point));
                if let Some((old, edge)) = behind {
                    let d = old.corners[(edge + 2) % 3];
                    let third = Tri {
                        corners: [point, a, d],
                        beside: [tri, old.beside[(edge + 1) % 3], two],
                        line: [line, old.line[(edge + 1) % 3], NONE],
                    };
                    let fourth = Tri {
                        corners: [point, d, b],
                        beside: [other, old.beside[(edge + 2) % 3], one],
                        line: [NONE, old.line[(edge + 2) % 3], line],
                    };
                    self.put_outer(other, third);
                    self.put_outer(two, fourth);
                    self.tris[tri as usize].beside[2] = other;
                    self.tris[one as usize].beside[0] = two;
                    self.open.push((other, point));
                    self.open.push((two, point));
                } else {
                    self.tris.pop();
                }
            }
            Place::Point(_) => {}
        }
        self.last = self.of[point as usize];
        self.settle(point);
        point
    }

    /// Three triangles from `point` to the edges of the one that was there.
    fn fan(&mut self, old: &Tri, first: usize, new: [u32; 3], point: u32) {
        for i in 0..3 {
            let edge = (first + i) % 3;
            let tri = Tri {
                corners: [point, old.corners[edge], old.corners[(edge + 1) % 3]],
                beside: [new[(i + 2) % 3], old.beside[edge], new[(i + 1) % 3]],
                line: [NONE, old.line[edge], NONE],
            };
            self.put_outer(new[i], tri);
            self.open.push((new[i], point));
        }
    }

    /// Puts a triangle whose first corner is a new point: only what is across from that has to
    /// be told.
    fn put_outer(&mut self, index: u32, tri: Tri) {
        for corner in tri.corners {
            self.of[corner as usize] = index;
        }
        let beside = tri.beside[1];
        if beside != NONE {
            let edge = self.edge_from(beside, tri.corners[2]);
            self.tris[beside as usize].beside[edge] = index;
        }
        self.tris[index as usize] = tri;
    }

    /// Turns edges around a new point until all is round.
    fn settle(&mut self, point: u32) {
        while let Some((tri, _)) = self.open.pop() {
            self.changed.push(tri);
            let edge = (self.edge_from(tri, point) + 1) % 3;
            if self.should_turn(tri, edge) {
                let other = self.flip(tri, edge);
                self.open.push((tri, point));
                self.open.push((other, point));
            }
        }
        self.changed.sort_unstable();
        self.changed.dedup();
    }

    fn should_turn(&self, tri: u32, edge: usize) -> bool {
        let Tri {
            corners,
            beside,
            line,
        } = self.tris[tri as usize];
        if beside[edge] == NONE || line[edge] != NONE {
            return false;
        }
        let across = self.across(tri, edge);
        in_circle(
            self.at(corners[0]),
            self.at(corners[1]),
            self.at(corners[2]),
            self.at(across),
        )
    }

    /// The corner on the other side of an edge.
    fn across(&self, tri: u32, edge: usize) -> u32 {
        let from = &self.tris[tri as usize];
        let other = from.beside[edge];
        let back = self.edge_from(other, from.corners[(edge + 1) % 3]);
        self.tris[other as usize].corners[(back + 2) % 3]
    }

    /// Turns the edge between two triangles into the other one of their four corners. Gives the
    /// second of the two. In both the turned edge ends at the corners that were across.
    fn flip(&mut self, tri: u32, edge: usize) -> u32 {
        let one = self.tris[tri as usize];
        let other = one.beside[edge];
        let (a, b) = (one.corners[edge], one.corners[(edge + 1) % 3]);
        let c = one.corners[(edge + 2) % 3];
        let back = self.edge_from(other, b);
        let two = self.tris[other as usize];
        let d = two.corners[(back + 2) % 3];
        let first = Tri {
            corners: [a, d, c],
            beside: [
                two.beside[(back + 1) % 3],
                other,
                one.beside[(edge + 2) % 3],
            ],
            line: [two.line[(back + 1) % 3], NONE, one.line[(edge + 2) % 3]],
        };
        let second = Tri {
            corners: [d, b, c],
            beside: [two.beside[(back + 2) % 3], one.beside[(edge + 1) % 3], tri],
            line: [two.line[(back + 2) % 3], one.line[(edge + 1) % 3], NONE],
        };
        self.tris[tri as usize] = first;
        self.tris[other as usize] = second;
        self.put(tri, first);
        self.put(other, second);
        other
    }

    /// The triangles around a point, counter-clockwise.
    fn around(&self, point: u32) -> impl Iterator<Item = (u32, usize)> + '_ {
        let first = self.of[point as usize];
        let mut next = first;
        std::iter::from_fn(move || {
            if next == NONE {
                return None;
            }
            let tri = next;
            let edge = self.edge_from(tri, point);
            next = self.tris[tri as usize].beside[(edge + 2) % 3];
            if next == first {
                next = NONE;
            }
            Some((tri, edge))
        })
    }

    /// Makes the line from `a` to `b` an edge and gives it a name. Says what is in the way if
    /// another line crosses it or a point lies on it, and leaves the net as it was.
    pub(crate) fn draw(&mut self, a: u32, b: u32, name: u32) -> Result<(), Hit> {
        self.open.clear();
        let mut start = None;
        let mut there = None;
        for (tri, edge) in self.around(a) {
            let Tri { corners, line, .. } = self.tris[tri as usize];
            let (right, left) = (corners[(edge + 1) % 3], corners[(edge + 2) % 3]);
            if right == b {
                if line[edge] != NONE {
                    return Err(Hit::Line(line[edge]));
                }
                there = Some((tri, edge));
                break;
            }
            let (off_right, off_left) = (self.turn(a, b, right), self.turn(a, b, left));
            if off_right == 0 && self.ahead(a, b, right) {
                return Err(Hit::Point(right));
            }
            if off_right < 0 && off_left > 0 {
                start = Some((tri, (edge + 1) % 3));
            }
        }
        if let Some((tri, edge)) = there {
            self.name(tri, edge, name);
            return Ok(());
        }
        let Some((mut tri, mut edge)) = start else {
            return Err(Hit::Point(a));
        };
        // Every edge that the line crosses, from its right end to its left one.
        loop {
            let Tri {
                corners,
                line,
                beside,
            } = self.tris[tri as usize];
            if line[edge] != NONE {
                return Err(Hit::Line(line[edge]));
            }
            let (right, left) = (corners[edge], corners[(edge + 1) % 3]);
            self.open.push((right, left));
            let next = beside[edge];
            let far = self.across(tri, edge);
            if far == b {
                break;
            }
            let back = self.edge_from(next, left);
            let side = self.turn(a, b, far);
            if side == 0 {
                return Err(Hit::Point(far));
            }
            // `back` runs from the left to the right end, then to `far`, then to the left.
            edge = (back + if side > 0 { 1 } else { 2 }) % 3;
            tri = next;
        }
        self.open.reverse();
        self.fresh.clear();
        // First in, first out, with those that cannot be turned yet put back.
        let mut waiting = std::collections::VecDeque::from(std::mem::take(&mut self.open));
        while let Some((right, left)) = waiting.pop_back() {
            let Some((tri, edge)) = self.find(right, left) else {
                continue;
            };
            let near = self.tris[tri as usize].corners[(edge + 2) % 3];
            let far = self.across(tri, edge);
            let bulges = self.turn(near, far, left) > 0 && self.turn(near, far, right) < 0;
            if !bulges {
                waiting.push_front((right, left));
                continue;
            }
            self.flip(tri, edge);
            let (one, two) = (self.turn(a, b, near), self.turn(a, b, far));
            if (one < 0 && two > 0) || (one > 0 && two < 0) {
                waiting.push_front(if one < 0 { (near, far) } else { (far, near) });
            } else if (near, far) != (a, b) && (near, far) != (b, a) {
                self.fresh.push((near, far));
            }
        }
        if let Some((tri, edge)) = self.find(a, b) {
            self.name(tri, edge, name);
        }
        // Round again beside it.
        let mut fresh = std::mem::take(&mut self.fresh);
        let mut turned = true;
        while turned {
            turned = false;
            for pair in &mut fresh {
                let Some((tri, edge)) = self.find(pair.0, pair.1) else {
                    continue;
                };
                if self.should_turn(tri, edge) {
                    let near = self.tris[tri as usize].corners[(edge + 2) % 3];
                    let far = self.across(tri, edge);
                    self.flip(tri, edge);
                    *pair = (near, far);
                    turned = true;
                }
            }
        }
        self.fresh = fresh;
        Ok(())
    }

    /// Whether `c`, which is on the line through both, lies from `a` towards `b`.
    fn ahead(&self, a: u32, b: u32, c: u32) -> bool {
        let (a, b, c) = (self.at(a), self.at(b), self.at(c));
        let along =
            |i: usize| (i64::from(b[i]) - i64::from(a[i])) * (i64::from(c[i]) - i64::from(a[i]));
        along(0) + along(1) > 0
    }

    fn name(&mut self, tri: u32, edge: usize, name: u32) {
        let from = &mut self.tris[tri as usize];
        from.line[edge] = name;
        let (other, end) = (from.beside[edge], from.corners[(edge + 1) % 3]);
        if other != NONE {
            let back = self.edge_from(other, end);
            self.tris[other as usize].line[back] = name;
        }
    }

    /// The triangle on the left of the edge from `a` to `b`.
    pub(crate) fn find(&self, a: u32, b: u32) -> Option<(u32, usize)> {
        if a < AROUND {
            // The way around a corner of the square is not closed.
            let mut all = self.around(b).map(|(tri, edge)| (tri, (edge + 2) % 3));
            return all.find(|&(tri, edge)| self.tris[tri as usize].corners[edge] == a);
        }
        self.around(a)
            .find(|&(tri, edge)| self.tris[tri as usize].corners[(edge + 1) % 3] == b)
    }
}

#[cfg(test)]
mod tests {
    use foundation::rng::Rng;

    use super::*;

    fn check(net: &Net) {
        for (index, tri) in net.tris.iter().enumerate() {
            let [a, b, c] = tri.corners;
            assert!(net.turn(a, b, c) > 0, "triangle {index} is turned over");
            for edge in 0..3 {
                let beside = tri.beside[edge];
                if beside == NONE {
                    continue;
                }
                let other = &net.tris[beside as usize];
                let end = tri.corners[(edge + 1) % 3];
                let back = other.corners.iter().position(|&c| c == end).unwrap();
                assert_eq!(other.corners[(back + 1) % 3], tri.corners[edge]);
                assert_eq!(other.beside[back], index as u32);
                assert_eq!(other.line[back], tri.line[edge]);
                assert!(!net.should_turn(index as u32, edge), "not round");
            }
        }
    }

    /// Few places, so that points fall on each other and on lines.
    #[test]
    fn nets_with_lines_are_whole_and_round() {
        let mut rng = Rng::from_seed(5);
        let mut net = Net::default();
        let (mut drawn, mut crossed, mut touched) = (0, 0, 0);
        for round in 0..300 {
            let side = if round % 2 == 0 { 12 } else { 16_000 };
            net.begin([0, 0], [side, side]);
            let mut place = || [0, 1].map(|_| (rng.next_u64() % (side as u64 + 1)) as i32);
            for _ in 0..40 {
                let at = place();
                let point = net.add(at);
                assert_eq!(net.points[point as usize], at);
            }
            check(&net);
            let mut lines = Vec::new();
            for name in 0..30u32 {
                let (a, b) = (net.add(place()), net.add(place()));
                if a == b {
                    continue;
                }
                match net.draw(a, b, name) {
                    Ok(()) => {
                        assert!(net.find(a, b).is_some(), "{a} to {b}");
                        lines.push((a, b, name));
                        drawn += 1;
                    }
                    Err(Hit::Line(_)) => crossed += 1,
                    Err(Hit::Point(point)) => {
                        assert_eq!(net.turn(a, b, point), 0);
                        touched += 1;
                    }
                }
                check(&net);
                for &(_, _, name) in &lines {
                    let there = net.tris.iter().any(|tri| tri.line.contains(&name));
                    assert!(there, "line {name} is gone, {round}, {lines:?}");
                }
            }
            for (_, _, name) in lines {
                let there = net.tris.iter().any(|tri| tri.line.contains(&name));
                assert!(there, "line {name} is gone");
            }
        }
        assert!(
            drawn > 1000 && crossed > 1000 && touched > 100,
            "{drawn} {crossed} {touched}"
        );
    }
}
