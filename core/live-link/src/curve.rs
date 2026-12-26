//! The shape of a [`Path`]: how long it is, where one is after so many metres and which way it
//! goes there, and which place of it is nearest to another.
//!
//! Between two points it is a cubic Bézier curve. A list of places along it, near enough to each
//! other to be nearly straight in between, turns metres into its parameter.

use foundation::quat::DQuat;
use foundation::transform::{DTransform, Transform};
use foundation::vec::DVec3;

use crate::level_document::{Bend, Path};

/// Steps that a piece is divided into at least.
const LEAST_STEPS: usize = 8;
const MOST_STEPS: usize = 256;
/// Metres and radians that one step is long at most, as far as [`MOST_STEPS`] allows.
const LONGEST_STEP: f64 = 1.0;
const WIDEST_TURN: f64 = 0.04;
/// How much of a metre along a path is level where it counts as upright, and where it does not any
/// more.
const UPRIGHT: f64 = 0.2;
const STEEP: f64 = 0.5;
/// Steps that share a ball around them, to find what is near.
const BUNCH: usize = 32;
/// How often the metres around the nearest place are halved to find it.
const HALVES: u32 = 24;

/// A place on a path.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    /// Metres from the beginning.
    pub along: f64,
    pub at: DVec3,
    /// The way the path goes.
    pub forward: DVec3,
    /// Its right side, level unless the path rolls.
    pub right: DVec3,
    pub width: f64,
}

impl Spot {
    pub fn up(&self) -> DVec3 {
        self.right.cross(self.forward)
    }

    /// The turn that brings -Z forward and Y up.
    pub fn rotation(&self) -> DQuat {
        let back = -self.forward;
        let columns = foundation::mat::DMat3::from_cols(self.right, self.up(), back);
        DQuat::from_mat3(columns).normalize()
    }
}

#[derive(Clone, Copy, Debug)]
struct Piece {
    /// The two ends and their handles.
    p: [DVec3; 4],
    width: [f64; 2],
    /// Radians.
    roll: [f64; 2],
}

impl Piece {
    fn at(&self, t: f64) -> DVec3 {
        let s = 1.0 - t;
        let [a, b, c, d] = self.p;
        a * (s * s * s) + b * (3.0 * s * s * t) + c * (3.0 * s * t * t) + d * (t * t * t)
    }

    /// How far it goes from here while `t` goes on by 1.
    fn slope(&self, t: f64) -> DVec3 {
        let s = 1.0 - t;
        let [a, b, c, d] = self.p;
        ((b - a) * (s * s) + (c - b) * (2.0 * s * t) + (d - c) * (t * t)) * 3.0
    }

    /// Which way it goes, also where a handle lies on its point.
    fn forward(&self, t: f64) -> DVec3 {
        let [a, b, c, d] = self.p;
        let slope = self.slope(t);
        let whole = (b - a).length() + (c - b).length() + (d - c).length();
        slope.try_normalize(whole * 1e-9).unwrap_or_else(|| {
            let near = 1e-3;
            let [from, to] = [t - near, t + near].map(|t| self.at(t.clamp(0.0, 1.0)));
            (to - from).try_normalize(0.0).unwrap_or(DVec3::Z)
        })
    }

    fn steps(&self) -> usize {
        let [a, b, c, d] = self.p;
        let length = (b - a).length() + (c - b).length() + (d - c).length();
        let sides = [b - a, c - b, d - c].map(|side| side.try_normalize(1e-9));
        let sides: Vec<DVec3> = sides.into_iter().flatten().collect();
        let turns = sides
            .windows(2)
            .map(|w| w[0].dot(w[1]).clamp(-1.0, 1.0).acos());
        // The curve turns faster than its handles on average, but not by more than this.
        let steps = (length / LONGEST_STEP).max(2.0 * turns.sum::<f64>() / WIDEST_TURN);
        (steps.ceil() as usize).clamp(LEAST_STEPS, MOST_STEPS)
    }
}

/// Turns a share of the metres of a step into the share of its parameter. `speeds` are those at its
/// ends, and `whole` is all of the parameter and all of the metres.
fn even_steps(part: f64, speeds: [f64; 2], (t, metres): (f64, f64)) -> f64 {
    if metres <= 0.0 || t <= 0.0 {
        return part;
    }
    // How fast the share grows at both ends. Beyond 3 it could go back in between.
    let [from, to] = speeds.map(|speed| (metres / (speed * t).max(1e-12)).min(3.0));
    let left = 1.0 - part;
    part * part * (3.0 - 2.0 * part) + from * part * left * left - to * part * part * left
}

fn ease(t: f64) -> f64 {
    t * t * (3.0 - 2.0 * t)
}

/// One of the places that the curve was measured at.
#[derive(Clone, Copy, Debug)]
struct Key {
    along: f64,
    at: DVec3,
    /// Level, without the roll.
    right: DVec3,
    piece: usize,
    t: f64,
    /// Metres that it goes on here while `t` goes on by 1.
    speed: f64,
}

#[derive(Clone, Debug)]
pub struct Curve {
    pieces: Vec<Piece>,
    /// The last one of a piece is at the place of the first one of the next.
    keys: Vec<Key>,
    /// Middle and radius of every [`BUNCH`] of steps.
    balls: Vec<(DVec3, f64)>,
    length: f64,
    closed: bool,
}

/// The handles of a point between two others that lets the path go smoothly through it. Long ways
/// weigh less than short ones, so that it does not swing out next to a short one.
fn smooth(before: DVec3, at: DVec3, after: DVec3) -> [DVec3; 2] {
    let (a, b) = ((at - before).length(), (after - at).length());
    if a <= 0.0 || b <= 0.0 {
        return [DVec3::ZERO; 2];
    }
    let slope = ((at - before) * (b / a) + (after - at) * (a / b)) * (1.0 / (a + b));
    [slope * (-a / 3.0), slope * (b / 3.0)]
}

fn pieces(path: &Path, scale: DVec3) -> Vec<Piece> {
    let sized = |v: [f32; 3]| {
        let [x, y, z] = v.map(f64::from);
        DVec3::new(x * scale.x, y * scale.y, z * scale.z)
    };
    let places: Vec<DVec3> = path.points.iter().map(|point| sized(point.at)).collect();
    let count = places.len();
    let next_to = |i: usize, step: usize| {
        let other = i + step;
        match path.closed {
            true => Some(places[other % count]),
            // One before the first is one after the last.
            false => (1..=count).contains(&other).then(|| places[other - 1]),
        }
    };
    let mut handles: Vec<[Option<DVec3>; 2]> = (0..count)
        .map(|i| match &path.points[i].bend {
            Bend::Corner => [Some(DVec3::ZERO); 2],
            Bend::Handles { before, after } => [Some(sized(*before)), Some(sized(*after))],
            Bend::Smooth => {
                let (before, after) = match path.closed {
                    true => (next_to(i, count - 1), next_to(i, 1)),
                    false => (next_to(i, 0), next_to(i, 2)),
                };
                match (before, after) {
                    (Some(before), Some(after)) => smooth(before, places[i], after).map(Some),
                    _ => [None; 2],
                }
            }
        })
        .collect();
    let ways = if path.closed {
        count
    } else {
        count.saturating_sub(1)
    };
    // The ends of an open path go towards the handle of their neighbour.
    if !path.closed && count > 1 {
        let toward = |from: usize, to: usize, handle: Option<DVec3>| match handle {
            Some(handle) => (places[to] + handle - places[from]) * 0.5,
            // Straight, and as fast everywhere.
            None => (places[to] - places[from]) * (1.0 / 3.0),
        };
        let first = toward(0, 1, handles[1][0]);
        let last = toward(count - 1, count - 2, handles[count - 2][1]);
        handles[0][1].get_or_insert(first);
        handles[count - 1][0].get_or_insert(last);
    }
    let width = |i: usize| f64::from(path.points[i].width.unwrap_or(path.width));
    let roll = |i: usize| f64::from(path.points[i].roll).to_radians();
    (0..ways)
        .map(|i| {
            let j = (i + 1) % count;
            let [out, back] = [handles[i][1], handles[j][0]].map(Option::unwrap_or_default);
            Piece {
                p: [places[i], places[i] + out, places[j] + back, places[j]],
                width: [width(i), width(j)],
                roll: [roll(i), roll(j)],
            }
        })
        .collect()
}

/// The handles before and after a point, counted from it: its own, or else those with which the path
/// goes through it smoothly. `None` if there is no such point.
pub fn handles_of(path: &Path, index: usize) -> Option<[[f32; 3]; 2]> {
    let mut path = path.clone();
    let count = path.points.len();
    let point = path.points.get_mut(index)?;
    if let Bend::Handles { before, after } = point.bend {
        return Some([before, after]);
    }
    point.bend = Bend::Smooth;
    let pieces = pieces(&path, DVec3::ONE);
    let into = if path.closed {
        Some((index + count - 1) % count)
    } else {
        index.checked_sub(1)
    };
    let before = into.and_then(|into| pieces.get(into));
    let before = before.map(|piece| piece.p[2] - piece.p[3]);
    let after = pieces.get(index).map(|piece| piece.p[1] - piece.p[0]);
    // The ends of an open path have only one that counts.
    let before = before.or(after.map(|after| -after))?;
    let after = after.unwrap_or(-before);
    Some([before, after].map(|handle| handle.to_array().map(|v| v as f32)))
}

/// Finds the right sides of the places of a path, one after the other. They are level, except where
/// the path is nearly upright. What is level turns around fast there, so they stay as they were.
struct Sides {
    last: Option<DVec3>,
    /// 1, or -1 after a path has gone over upright and the head hangs down, as in a looping.
    way: f64,
    upright: bool,
}

impl Sides {
    fn next(&mut self, forward: DVec3) -> DVec3 {
        let level = forward.cross(DVec3::Y);
        let share = ease(((level.length() - UPRIGHT) / (STEEP - UPRIGHT)).clamp(0.0, 1.0));
        let level = level.try_normalize(1e-4);
        let Some(last) = self.last else {
            let first = level.unwrap_or(DVec3::X);
            (self.last, self.upright) = (Some(first), share < 1.0);
            return first;
        };
        let kept = last - forward * last.dot(forward);
        let kept = kept.try_normalize(1e-9).unwrap_or(last);
        // Only here it can go over. A sharp bend on the level is none.
        if let Some(level) = level.filter(|_| self.upright || share < 1.0) {
            self.way = if level.dot(kept) < 0.0 { -1.0 } else { 1.0 };
        }
        self.upright = share < 1.0;
        let right = match level {
            None => kept,
            Some(level) if share >= 1.0 => level * self.way,
            Some(level) => {
                let level = level * self.way;
                kept.lerp(level, share).try_normalize(1e-9).unwrap_or(level)
            }
        };
        self.last = Some(right);
        right
    }
}

impl Curve {
    /// The shape of a path in the space of its entity, stretched by the size of that. A path that
    /// has not passed its check has no length.
    pub fn new(path: &Path, scale: DVec3) -> Self {
        let pieces = pieces(path, scale);
        let mut keys: Vec<Key> = Vec::new();
        let mut along = 0.0;
        let mut sides = Sides {
            last: None,
            way: 1.0,
            upright: false,
        };
        for (index, piece) in pieces.iter().enumerate() {
            let steps = piece.steps();
            let mut before = piece.at(0.0);
            for step in 0..=steps {
                let t = step as f64 / steps as f64;
                let at = piece.at(t);
                // Two more places in between make the length of a bend right.
                if step > 0 {
                    let part = 1.0 / steps as f64;
                    let inner = [1.0 / 3.0, 2.0 / 3.0].map(|n| piece.at(t - part * (1.0 - n)));
                    let chord = (at - before).length();
                    let three = (inner[0] - before).length()
                        + (inner[1] - inner[0]).length()
                        + (at - inner[1]).length();
                    along += three + (three - chord) / 8.0;
                }
                let right = sides.next(piece.forward(t));
                keys.push(Key {
                    along,
                    at,
                    right,
                    piece: index,
                    t,
                    speed: piece.slope(t).length(),
                });
                before = at;
            }
        }
        let balls = keys
            .windows(2)
            .collect::<Vec<_>>()
            .chunks(BUNCH)
            .map(|steps| {
                let places = steps.iter().flat_map(|step| [step[0].at, step[1].at]);
                let first = steps[0][0].at;
                let (low, high) = (places.clone()).fold((first, first), |(low, high), at| {
                    (low.min(at), high.max(at))
                });
                let middle = (low + high) * 0.5;
                let far = places.map(|at| (at - middle).length()).fold(0.0, f64::max);
                (middle, far)
            })
            .collect();
        Self {
            pieces,
            keys,
            balls,
            length: along,
            closed: path.closed,
        }
    }

    /// In metres.
    pub fn length(&self) -> f64 {
        self.length
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// The same place of the path, counted from its beginning. A closed path goes round and round,
    /// an open one ends.
    pub fn within(&self, along: f64) -> f64 {
        if !along.is_finite() || self.length <= 0.0 {
            0.0
        } else if self.closed {
            along.rem_euclid(self.length)
        } else {
            along.clamp(0.0, self.length)
        }
    }

    /// Where one is after so many metres.
    pub fn spot(&self, along: f64) -> Spot {
        let along = self.within(along);
        let after = self.keys.partition_point(|key| key.along <= along);
        let after = after.clamp(1, self.keys.len().saturating_sub(1).max(1));
        let (Some(a), Some(b)) = (self.keys.get(after - 1), self.keys.get(after)) else {
            return Spot {
                along: 0.0,
                at: DVec3::ZERO,
                forward: -DVec3::Z,
                right: DVec3::X,
                width: 0.0,
            };
        };
        let way = b.along - a.along;
        let part = if way > 0.0 {
            (along - a.along) / way
        } else {
            0.0
        };
        self.between(a, b, part.clamp(0.0, 1.0), along)
    }

    fn between(&self, a: &Key, b: &Key, part: f64, along: f64) -> Spot {
        // Between two pieces nothing lies.
        let from = if a.piece == b.piece { a.t } else { 0.0 };
        let piece = &self.pieces[b.piece];
        let start = if a.piece == b.piece {
            a.speed
        } else {
            piece.slope(0.0).length()
        };
        let t = from
            + (b.t - from) * even_steps(part, [start, b.speed], (b.t - from, b.along - a.along));
        let forward = piece.forward(t);
        let right = a.right.lerp(b.right, part);
        let right = (right - forward * right.dot(forward))
            .try_normalize(1e-9)
            .unwrap_or(b.right);
        let even = |[from, to]: [f64; 2]| from + (to - from) * ease(t);
        let roll = even(piece.roll);
        let up = right.cross(forward);
        Spot {
            along,
            at: piece.at(t),
            forward,
            right: right * roll.cos() - up * roll.sin(),
            width: even(piece.width),
        }
    }

    /// The place of the path that is nearest to another one, and how far away it is.
    pub fn nearest(&self, to: DVec3) -> (f64, f64) {
        self.nearest_by(to, DVec3::ONE)
    }

    /// The same for somebody who looks from above and sees no heights.
    pub fn nearest_on_ground(&self, to: DVec3) -> (f64, f64) {
        self.nearest_by(to, DVec3::new(1.0, 0.0, 1.0))
    }

    fn nearest_by(&self, to: DVec3, counts: DVec3) -> (f64, f64) {
        let flat = |v: DVec3| DVec3::new(v.x * counts.x, v.y * counts.y, v.z * counts.z);
        let to = flat(to);
        let mut order: Vec<(f64, usize)> = (self.balls.iter().enumerate())
            .map(|(bunch, (middle, far))| ((flat(*middle) - to).length() - far, bunch))
            .collect();
        order.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let (mut best, mut found, mut long) = (f64::INFINITY, 0.0, 0.0);
        for (least, bunch) in order {
            if least > best {
                break;
            }
            let first = bunch * BUNCH;
            let last = (first + BUNCH).min(self.keys.len() - 1);
            for step in self.keys[first..=last].windows(2) {
                let (a, way) = (flat(step[0].at), flat(step[1].at - step[0].at));
                let square = way.length_sq();
                if square <= 0.0 && step[0].piece != step[1].piece {
                    continue;
                }
                let part = if square > 0.0 {
                    ((to - a).dot(way) / square).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let away = (a + way * part - to).length();
                if away < best {
                    best = away;
                    long = step[1].along - step[0].along;
                    found = step[0].along + long * part;
                }
            }
        }
        if best.is_infinite() {
            return (0.0, to.length());
        }
        // The steps are straight and the path is not. Before the nearest place it comes nearer, and
        // after that it goes away.
        let away = |along: f64| (flat(self.spot(along).at) - to).length();
        let nearer = |along: f64| {
            let spot = self.spot(along);
            (to - flat(spot.at)).dot(flat(spot.forward)) > 0.0
        };
        let (mut low, mut high) = (found - long, found + long);
        if !self.closed {
            (low, high) = (low.max(0.0), high.min(self.length));
        }
        for _ in 0..HALVES {
            let middle = (low + high) * 0.5;
            if nearer(middle) {
                low = middle;
            } else {
                high = middle;
            }
        }
        let (exact, rough) = ((low + high) * 0.5, away(found));
        let least = away(exact);
        if least <= rough {
            (self.within(exact), least)
        } else {
            (found, rough)
        }
    }

    /// Where the points of the path are, in metres from its beginning.
    pub fn points(&self) -> impl Iterator<Item = f64> + '_ {
        let first = self.keys.iter().filter(|key| key.t == 0.0);
        let last = (!self.closed).then_some(self.length);
        first.map(|key| key.along).chain(last)
    }

    /// Places on the path that are at most `longest` metres apart, both ends included, and so many
    /// more in its bends that it is never further than `off` metres from the straight lines between
    /// them. Every point of the path between `from` and `to` is among them. At a sharp corner the
    /// right side is half way between the two, and as far away as both sides go on to.
    pub fn spots(&self, from: f64, to: f64, longest: f64, off: f64) -> Vec<Spot> {
        let mut stops: Vec<f64> = vec![from];
        let inner = self
            .points()
            .filter(|at| *at > from + 1e-6 && *at < to - 1e-6);
        stops.extend(inner);
        stops.push(to);
        let mut out = vec![self.corner(from)];
        for ends in stops.windows(2) {
            let [start, end] = [ends[0], ends[1]];
            let parts = ((end - start) / longest).ceil().max(1.0) as usize;
            let step = (end - start) / parts as f64;
            for part in 0..parts {
                let next = match part + 1 == parts {
                    true => self.corner(end),
                    false => self.spot(start + step * (part + 1) as f64),
                };
                if let Some(last) = out.last().copied() {
                    let ends = [start + step * part as f64, start + step * (part + 1) as f64];
                    self.divide(ends, last, next, off, 6, &mut out);
                }
            }
        }
        out
    }

    /// Adds what lies after `a` up to `b`.
    fn divide(
        &self,
        [from, to]: [f64; 2],
        a: Spot,
        b: Spot,
        off: f64,
        more: u32,
        out: &mut Vec<Spot>,
    ) {
        let along = (from + to) * 0.5;
        let middle = self.spot(along);
        let straight = (a.at + b.at) * 0.5;
        // Where the edges are matters as well, but not at corners, whose edges stick out.
        let edges = |spot: &Spot| spot.right * (spot.width * 0.5);
        let ends = [self.beside(from, 1e-6), self.beside(to, -1e-6)];
        let edge = edges(&middle) - (edges(&ends[0]) + edges(&ends[1])) * 0.5;
        if (middle.at - straight).length() + edge.length() > off && more > 0 {
            self.divide([from, along], a, middle, off, more - 1, out);
            self.divide([along, to], middle, b, off, more - 1, out);
        } else {
            // The end of a closed path is its beginning, but not here.
            out.push(Spot { along: to, ..b });
        }
    }

    /// A place as it is a little before or after it.
    fn beside(&self, along: f64, by: f64) -> Spot {
        let near = self.spot(if self.closed {
            along + by
        } else {
            (along + by).clamp(0.0, self.length)
        });
        Spot {
            at: self.spot(along).at,
            ..near
        }
    }

    /// A place where the path may have a corner.
    fn corner(&self, along: f64) -> Spot {
        let (before, after) = (self.beside(along, -1e-6), self.beside(along, 1e-6));
        let here = self.spot(along);
        if before.forward.dot(after.forward) > 0.999 {
            return Spot { along, ..here };
        }
        let right = (before.right + after.right).try_normalize(1e-6);
        let right = right.unwrap_or(after.right);
        let forward = (before.forward + after.forward).try_normalize(1e-6);
        Spot {
            along,
            at: here.at,
            forward: forward.unwrap_or(after.forward),
            right,
            width: here.width / right.dot(after.right).max(0.35),
        }
    }
}

/// A path where it is in the world.
#[derive(Clone, Debug)]
pub struct Way {
    curve: Curve,
    /// Without its size, which is in the curve.
    stands: DTransform,
}

impl Way {
    /// `place` is the one of the entity with the path.
    pub fn new(path: &Path, place: Transform) -> Self {
        let turn = place.rotation;
        let turn = DQuat::new(turn.w.into(), turn.x.into(), turn.y.into(), turn.z.into());
        let turn = turn.normalize_or_identity(1e-12);
        Self {
            curve: Curve::new(path, place.scale.into()),
            stands: DTransform::new(place.translation.into(), turn, DVec3::ONE),
        }
    }

    pub fn length(&self) -> f64 {
        self.curve.length()
    }

    pub fn is_closed(&self) -> bool {
        self.curve.is_closed()
    }

    /// See [`Curve::within`].
    pub fn within(&self, along: f64) -> f64 {
        self.curve.within(along)
    }

    pub fn spot(&self, along: f64) -> Spot {
        self.placed(self.curve.spot(along))
    }

    /// See [`Curve::points`].
    pub fn points(&self) -> impl Iterator<Item = f64> + '_ {
        self.curve.points()
    }

    /// See [`Curve::spots`].
    pub fn spots(&self, from: f64, to: f64, longest: f64, off: f64) -> Vec<Spot> {
        let spots = self.curve.spots(from, to, longest, off).into_iter();
        spots.map(|spot| self.placed(spot)).collect()
    }

    /// See [`Curve::nearest`].
    pub fn nearest(&self, to: DVec3) -> (f64, f64) {
        let turned = to - self.stands.translation;
        self.curve
            .nearest(self.stands.rotation.conjugate().rotate_vec(turned))
    }

    fn placed(&self, spot: Spot) -> Spot {
        let turned = |v: DVec3| self.stands.rotation.rotate_vec(v);
        Spot {
            at: self.stands.transform_point(spot.at),
            forward: turned(spot.forward),
            right: turned(spot.right),
            ..spot
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::level_document::PathPoint;

    fn path(closed: bool, points: &[[f32; 3]]) -> Path {
        Path {
            closed,
            points: points.iter().map(|at| PathPoint::new(*at)).collect(),
            ..Path::default()
        }
    }

    fn close(a: DVec3, b: [f64; 3], within: f64) {
        assert!((a - DVec3::from_array(b)).length() < within, "{a:?} {b:?}");
    }

    #[test]
    fn a_straight_path_is_as_long_as_it_looks() {
        let curve = Curve::new(&path(false, &[[0.0; 3], [0.0, 0.0, -30.0]]), DVec3::ONE);
        assert!((curve.length() - 30.0).abs() < 1e-9, "{}", curve.length());
        let spot = curve.spot(12.5);
        close(spot.at, [0.0, 0.0, -12.5], 1e-9);
        close(spot.forward, [0.0, 0.0, -1.0], 1e-9);
        close(spot.right, [1.0, 0.0, 0.0], 1e-9);
        close(spot.up(), [0.0, 1.0, 0.0], 1e-9);
        assert_eq!(spot.width, 4.0);
        close(
            spot.rotation().rotate_vec(-DVec3::Z),
            [0.0, 0.0, -1.0],
            1e-9,
        );
        assert_eq!(curve.within(99.0), 30.0);
        let twice = Curve::new(
            &path(false, &[[0.0; 3], [0.0, 0.0, -30.0]]),
            DVec3::new(1.0, 1.0, 2.0),
        );
        assert!((twice.length() - 60.0).abs() < 1e-9);
    }

    #[test]
    fn a_ring_of_points_is_nearly_a_circle() {
        let ring: Vec<[f32; 3]> = (0..16)
            .map(|i| {
                let turn = i as f32 / 16.0 * std::f32::consts::TAU;
                [10.0 * turn.cos(), 0.0, 10.0 * turn.sin()]
            })
            .collect();
        let curve = Curve::new(&path(true, &ring), DVec3::ONE);
        let round = 20.0 * std::f64::consts::PI;
        assert!((curve.length() - round).abs() < 0.02, "{}", curve.length());
        for i in 0..200 {
            let spot = curve.spot(curve.length() * f64::from(i) / 200.0);
            assert!((spot.at.length() - 10.0).abs() < 0.01, "{spot:?}");
            // From x to z is to the right, so the middle is on the right side.
            assert!(spot.right.dot(-spot.at) > 9.9, "{spot:?}");
        }
        assert!((curve.within(curve.length() + 3.0) - 3.0).abs() < 1e-9);
        assert_eq!(curve.points().count(), 16);
    }

    #[test]
    fn metres_along_a_bend_are_metres() {
        let mut bent = path(
            false,
            &[
                [0.0; 3],
                [10.0, 2.0, 0.0],
                [12.0, 5.0, 30.0],
                [60.0, 0.0, 10.0],
            ],
        );
        bent.points[1].bend = Bend::Handles {
            before: [-3.0, 0.0, -2.0],
            after: [9.0, 0.0, 6.0],
        };
        let curve = Curve::new(&bent, DVec3::ONE);
        let steps = 4_000;
        let part = curve.length() / f64::from(steps);
        let mut at = curve.spot(0.0).at;
        for step in 1..=steps {
            let next = curve.spot(part * f64::from(step));
            let went = (next.at - at).length();
            assert!(
                (went - part).abs() < part * 0.02,
                "step {step}: {went} {part}"
            );
            at = next.at;
        }
        let places: Vec<DVec3> = curve.points().map(|along| curve.spot(along).at).collect();
        close(places[1], [10.0, 2.0, 0.0], 1e-6);
        close(places[2], [12.0, 5.0, 30.0], 1e-6);
        close(places[3], [60.0, 0.0, 10.0], 1e-6);
    }

    #[test]
    fn the_nearest_place_is_found() {
        let bent = path(
            false,
            &[
                [0.0; 3],
                [40.0, 3.0, 5.0],
                [45.0, 0.0, 60.0],
                [-10.0, 8.0, 70.0],
            ],
        );
        let curve = Curve::new(&bent, DVec3::ONE);
        for i in 0..60 {
            let i = f64::from(i);
            let to = DVec3::new(i * 1.3 - 10.0, (i * 0.7).sin() * 4.0, 80.0 - i * 1.5);
            let (_, away) = curve.nearest(to);
            let (_, flat) = curve.nearest_on_ground(to);
            let (mut least, mut least_flat) = (f64::INFINITY, f64::INFINITY);
            for n in 0..=20_000 {
                let way = curve.spot(curve.length() * f64::from(n) / 20_000.0).at - to;
                least = least.min(way.length());
                least_flat = least_flat.min(way.x.hypot(way.z));
            }
            assert!((away - least).abs() < 1e-3, "{to:?}: {away} {least}");
            assert!(
                (flat - least_flat).abs() < 1e-3,
                "{to:?}: {flat} {least_flat}"
            );
        }
    }

    #[test]
    fn corners_are_sharp_and_a_looping_goes_round() {
        let mut corner = path(false, &[[0.0; 3], [10.0, 0.0, 0.0], [10.0, 0.0, 10.0]]);
        for point in &mut corner.points {
            point.bend = Bend::Corner;
        }
        let curve = Curve::new(&corner, DVec3::ONE);
        assert!((curve.length() - 20.0).abs() < 1e-6, "{}", curve.length());
        close(curve.spot(9.9).forward, [1.0, 0.0, 0.0], 1e-6);
        close(curve.spot(10.1).forward, [0.0, 0.0, 1.0], 1e-6);
        // Whichever way it turns, up stays up.
        for turn in [-1.0, 1.0] {
            corner.points[2].at[2] = 10.0 * turn;
            let curve = Curve::new(&corner, DVec3::ONE);
            for along in [5.0, 10.0, 15.0] {
                close(curve.spot(along).up(), [0.0, 1.0, 0.0], 1e-6);
            }
        }
        // The sides meet where they would without the corner.
        let spots = curve.spots(0.0, 20.0, 50.0, 0.02);
        assert_eq!(spots.len(), 3, "{spots:?}");
        let side = spots[1].at + spots[1].right * (spots[1].width * 0.5);
        close(side, [8.0, 0.0, 2.0], 1e-4);

        let round: Vec<[f32; 3]> = (0..=16)
            .map(|i| {
                let turn = i as f32 / 16.0 * std::f32::consts::TAU;
                [i as f32 * 0.5, 10.0 - 10.0 * turn.cos(), -10.0 * turn.sin()]
            })
            .collect();
        let curve = Curve::new(&path(false, &round), DVec3::ONE);
        let steps = 500;
        let mut up = curve.spot(0.0).up();
        assert!(up.y > 0.9);
        for step in 1..=steps {
            let next = curve
                .spot(curve.length() * f64::from(step) / f64::from(steps))
                .up();
            assert!(next.dot(up) > 0.9, "step {step}: {up:?} {next:?}");
            up = next;
        }
        assert!(curve.spot(curve.length() * 0.5).up().y < -0.9);
        assert!(up.y > 0.9);
    }

    #[test]
    fn it_rolls_and_widens_between_its_points() {
        let mut lane = path(false, &[[0.0; 3], [0.0, 0.0, -20.0]]);
        lane.points[1].roll = 30.0;
        lane.points[1].width = Some(8.0);
        let curve = Curve::new(&lane, DVec3::ONE);
        let half = curve.spot(10.0);
        assert!((half.width - 6.0).abs() < 1e-6);
        // It leans to the right: that side is lower.
        assert!(
            (half.right.y + 15f64.to_radians().sin()).abs() < 1e-6,
            "{half:?}"
        );
    }

    #[test]
    fn straight_ways_need_few_places_and_bends_more() {
        let way = path(false, &[[0.0; 3], [0.0, 0.0, -100.0]]);
        let curve = Curve::new(&way, DVec3::ONE);
        let spots = curve.spots(0.0, 100.0, 25.0, 0.02);
        assert_eq!(spots.len(), 5);
        let bend = path(false, &[[0.0; 3], [30.0, 0.0, 0.0], [30.0, 0.0, 30.0]]);
        let curve = Curve::new(&bend, DVec3::ONE);
        let spots = curve.spots(0.0, curve.length(), 25.0, 0.02);
        assert!((10..100).contains(&spots.len()), "{}", spots.len());
        for two in spots.windows(2) {
            let middle = curve.spot((two[0].along + two[1].along) * 0.5).at;
            assert!((middle - (two[0].at + two[1].at) * 0.5).length() < 0.02);
        }
    }
}
