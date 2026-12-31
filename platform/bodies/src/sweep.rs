//! When two moving shapes meet, and stopping what would have passed through something in a step.
//!
//! After Box3D's `distance.c` (`b3TimeOfImpact`), `shape.c` and `solver.c` (MIT, © Erin Catto).

use std::ops::Range;

use foundation::quat::DQuat;
use foundation::vec::DVec3;

use crate::NONE;
use crate::axle::Axle;
use crate::body::{Body, Kind, flag};
use crate::broad::Broad;
use crate::collider::Collider;
use crate::contact::{self, Contact};
use crate::distance::{Cloud, Ends, Place, cores, cores_wide, exact};
use crate::hidden::{Around, Floors};
use crate::joint::Joint;
use crate::math::{Aabb, Pose, Quat, Vec3, boxed, quat_from_axis_angle, unit};
use crate::shape::Shape;
use crate::simd::{Wide, on_widest};
use crate::solver::{at_most, free, free_to_turn, short_way, swing};
use crate::step::Step;
use crate::surface::Surface;
use crate::team::Team;
use crate::tuning::{SLOP, SWEEP_TURN};

/// How something moves during a step: its centre straight on and evenly, and turning about it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sweep {
    /// The centre as the body sees it.
    pub local_centre: Vec3,
    pub centres: [Vec3; 2],
    pub turns: [Quat; 2],
}

impl Sweep {
    /// Of something that stays where it is.
    pub fn still(pose: &Pose) -> Self {
        Self {
            local_centre: Vec3::ZERO,
            centres: [pose.at; 2],
            turns: [pose.turn; 2],
        }
    }

    /// Of what the last step did to a body.
    pub fn of(body: &Body) -> Self {
        Self {
            local_centre: body.local_centre,
            centres: [body.last_centre, body.centre],
            turns: [body.last_turn, body.pose.turn],
        }
    }

    /// Where it is at a part of the way from 0 to 1.
    pub fn at(&self, part: f32) -> Pose {
        let [p, q] = self.turns;
        let there = if dot(p, q) < 0.0 { -part } else { part };
        let mix = |p: f32, q: f32| p * (1.0 - part) + q * there;
        let turn = unit(Quat::new(
            mix(p.w, q.w),
            mix(p.x, q.x),
            mix(p.y, q.y),
            mix(p.z, q.z),
        ));
        let centre = self.centre(part);
        Pose::new(centre - turn.rotate_vec(self.local_centre), turn)
    }

    pub fn centre(&self, part: f32) -> Vec3 {
        self.centres[0] * (1.0 - part) + self.centres[1] * part
    }
}

/// The way that a body took in the last step, cut into parts in which it turns so little that each is a
/// [`Sweep`]. In a step something thin can turn all the way round, and two places do not tell that.
///
/// How it turned about its axle is left out, as nothing gets in the way of that.
struct Way {
    whole: Sweep,
    /// How it turned in all, about this axis and so far.
    axis: Vec3,
    angle: f32,
    parts: u32,
    /// What is left out, before all else.
    about: Quat,
}

impl Way {
    fn of(body: &Body) -> Self {
        let mut whole = Sweep::of(body);
        let [first, last] = whole.turns;
        let mut turn = last * first.conjugate();
        let mut about = Quat::IDENTITY;
        let whole_turn = std::f32::consts::TAU * f32::from(body.whole_turns);
        // A hull that turns by less than that still has corners to look at.
        let far = body.whole_turns != 0 || turn.w.abs() < COS_HALF_SWEEP_TURN;
        let round = match body.axle {
            Axle::None | Axle::OnBalls => false,
            Axle::Sides(_) => far,
            Axle::Ball | Axle::Round(_) | Axle::Balls(_) => true,
        };
        if round && let Some(axle) = body.axle.way() {
            let swings = swing(first.rotate_vec(axle), turn);
            about = swings.conjugate() * turn;
            turn = swings;
            whole.turns[1] = unit(swings * first);
        }
        let (axis, angle) = if far {
            short_way(turn, body.spin)
        } else {
            (Vec3::Y, 0.0)
        };
        let angle = angle + whole_turn;
        Self {
            whole,
            axis,
            angle,
            parts: (angle.abs() / SWEEP_TURN).ceil().max(1.0) as u32,
            about,
        }
    }

    /// What is `done` of the way, from 0 to 1.
    fn turn(&self, done: f32) -> Quat {
        unit(quat_from_axis_angle(self.axis, self.angle * done) * self.whole.turns[0])
    }

    fn part(&self, i: u32) -> Sweep {
        if self.parts == 1 {
            return self.whole;
        }
        let ends = [i, i + 1].map(|end| end as f32 / self.parts as f32);
        Sweep {
            local_centre: self.whole.local_centre,
            centres: ends.map(|end| self.whole.centre(end)),
            turns: ends.map(|end| {
                if end == 1.0 {
                    self.whole.turns[1]
                } else {
                    self.turn(end)
                }
            }),
        }
    }

    /// Where the body was then, with how it had turned about its axle.
    fn at(&self, done: f32) -> Pose {
        let bare = if self.parts == 1 {
            self.whole.at(done)
        } else {
            let i = ((done * self.parts as f32) as u32).min(self.parts - 1);
            self.part(i).at(done * self.parts as f32 - i as f32)
        };
        if self.about == Quat::IDENTITY {
            return bare;
        }
        // `about` is in the world of the first moment: before it swung.
        let first = self.whole.turns[0];
        let some = Sweep {
            local_centre: Vec3::ZERO,
            centres: [Vec3::ZERO; 2],
            turns: [Quat::IDENTITY, self.about],
        };
        let swung = bare.turn * first.conjugate();
        let turn = unit(swung * some.at(done).turn * first);
        let centre = self.whole.centre(done);
        Pose::new(centre - turn.rotate_vec(self.whole.local_centre), turn)
    }
}

/// Of half of [`SWEEP_TURN`].
const COS_HALF_SWEEP_TURN: f32 = 0.923_879_5;

fn dot(p: Quat, q: Quat) -> f32 {
    p.w * q.w + p.x * q.x + p.y * q.y + p.z * q.z
}

/// A [`Sweep`] for exact work.
#[derive(Clone, Copy)]
pub(crate) struct Path {
    local_centre: DVec3,
    centres: [DVec3; 2],
    turns: [DQuat; 2],
    still: bool,
    first: Place,
}

impl From<&Sweep> for Path {
    fn from(sweep: &Sweep) -> Self {
        let [p, q] = sweep.turns.map(exact);
        let same = p.w * q.w + p.x * q.x + p.y * q.y + p.z * q.z;
        let q = if same < 0.0 {
            DQuat::new(-q.w, -q.x, -q.y, -q.z)
        } else {
            q
        };
        let mut path = Self {
            local_centre: sweep.local_centre.into(),
            centres: sweep.centres.map(DVec3::from),
            turns: [p, q],
            still: p == q,
            first: Place {
                at: DVec3::ZERO,
                turn: p.to_mat3(),
            },
        };
        path.first.at = path.centres[0] - path.first.way(path.local_centre);
        path
    }
}

impl Path {
    #[inline(always)]
    pub fn at(&self, part: f64) -> Place {
        let mut place = self.first;
        if !self.still {
            let [p, q] = self.turns;
            let mix = |p: f64, q: f64| p + (q - p) * part;
            let turn = DQuat::new(mix(p.w, q.w), mix(p.x, q.x), mix(p.y, q.y), mix(p.z, q.z));
            place.turn = turn.to_mat3();
        }
        let centre = self.centres[0] + (self.centres[1] - self.centres[0]) * part;
        place.at = centre - place.way(self.local_centre);
        place
    }
}

/// Where two shapes met.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Impact {
    /// The part of the way after which they touched. Zero if they did from the beginning.
    pub part: f32,
    /// Of length one, from the first to the second; zero if they began inside each other.
    pub normal: Vec3,
    /// In the world.
    pub point: Vec3,
    /// See [`Stop::pokes`].
    pub(crate) pokes: bool,
    /// See [`Stop::turns`].
    pub(crate) turns: bool,
}

/// The first moment, before `most` of the way, at which `b` comes as close to `a` as things rest on each
/// other. `None` if they never do.
///
/// A corner that dips in and out again within one step while it turns may be missed. What is on the other
/// side at the end is not.
pub fn time_of_impact(
    a: &Cloud,
    sweep_a: &Sweep,
    b: &Cloud,
    sweep_b: &Sweep,
    most: f32,
) -> Option<Impact> {
    let gap = f64::from(SLOP).max(f64::from(a.radius) + f64::from(b.radius));
    let slack = 0.25 * f64::from(SLOP);
    meet(
        a,
        &sweep_a.into(),
        b,
        &sweep_b.into(),
        most.into(),
        [gap, slack],
    )
}

on_widest! {
    /// [`time_of_impact`] that ends when the points of both are so far apart, give or take so much.
    fn meet(a: &Cloud<'_>, path_a: &Path, b: &Cloud<'_>, path_b: &Path, most: f64, gap: [f64; 2]) -> Option<Impact> = meet_wide;
}

const MOST_ROUNDS: usize = 100;
const MOST_CUTS: usize = 50;

#[inline(always)]
fn meet_wide<W: Wide>(
    a: &Cloud<'_>,
    path_a: &Path,
    b: &Cloud<'_>,
    path_b: &Path,
    most: f64,
    [gap, slack]: [f64; 2],
) -> Option<Impact> {
    let mut ends = Ends::default();
    let mut now = 0.0;
    let mut round = 0;
    loop {
        round += 1;
        let (place_a, place_b) = (path_a.at(now), path_b.at(now));
        let near = cores_wide::<W>(a, b, &place_a.seen(&place_b), &mut ends, f64::INFINITY);
        // The point halfway between the surfaces.
        let impact = |part: f64| {
            let (ra, rb) = (f64::from(a.radius), f64::from(b.radius));
            let middle = (near.a + near.b + near.normal * (ra - rb)) * 0.5;
            Some(Impact {
                part: part as f32,
                normal: place_a.way(near.normal).into(),
                point: place_a.point(middle).into(),
                pokes: false,
                turns: false,
            })
        };
        // If it takes too long, which happens to a capsule that turns around the corner of a triangle,
        // this is still a moment at which nothing has passed yet.
        if near.gap <= gap + slack || round == MOST_ROUNDS {
            return impact(now);
        }

        // Along this direction they are apart now. Until when?
        let mut between = Between::new(a, path_a, b, path_b, &ends, place_a.way(near.normal), now);
        let mut then = most;
        let mut cuts = 0;
        while cuts <= a.count() + b.count() {
            let (at_end, ends) = between.least::<W>(then);
            if at_end >= gap - slack {
                if let Direction::Fixed(_) = between.direction {
                    // Only the end of the way says that they never meet.
                    if at_end > gap + slack && then == most {
                        return None;
                    }
                    now = then;
                    break;
                }
                // A direction that turned on the way may have the two in front of each other, or just
                // touching, although one went through. So it counts only if the one from the beginning
                // still has them on the same side; else that one, which stays, has to find it.
                let stays = Direction::Fixed(between.way(&place_a, &place_b));
                between.direction = stays;
                if at_end <= gap + slack && between.least::<W>(then).0 >= 0.0 {
                    now = then;
                    break;
                }
                then = most;
                cuts = 0;
                continue;
            }
            let at_start = between.of(ends, now);
            if at_start <= gap + slack {
                return impact(now);
            }
            then = between.cut(ends, [now, then], [at_start, at_end], gap, slack);
            cuts += 1;
        }
    }
}

/// A direction that parts two shapes, which may turn with one of them or both.
#[derive(Clone, Copy)]
enum Direction {
    Fixed(DVec3),
    /// Square to a face of the first or the second.
    OfA(DVec3),
    OfB(DVec3),
    /// Square to an edge of each.
    Edges(DVec3, DVec3),
}

/// How far two shapes are apart along a direction, from moment to moment.
struct Between<'a> {
    a: &'a Cloud<'a>,
    b: &'a Cloud<'a>,
    path_a: &'a Path,
    path_b: &'a Path,
    direction: Direction,
    /// A point on the face, if the direction is that of one: always the farthest of that shape.
    face: DVec3,
}

/// Which way it goes from the first of these points to the second.
#[inline(always)]
fn edge(of: &Cloud, i: [u16; 3]) -> DVec3 {
    let edge = of.point(i[1]) - of.point(i[0]);
    edge * (1.0 / edge.length())
}

/// All that are different, in front; the rest are repetitions.
#[inline(always)]
fn different(all: [u16; 3], count: usize) -> ([u16; 3], usize) {
    let (mut found, mut n) = ([all[0]; 3], 1);
    for &i in &all[1..count] {
        if !found[..n].contains(&i) {
            found[n] = i;
            n += 1;
        }
    }
    (found, n)
}

impl<'a> Between<'a> {
    /// Out of the corners that were closest at the moment `now`, when `normal` parted the two.
    #[inline(always)]
    fn new(
        a: &'a Cloud<'a>,
        path_a: &'a Path,
        b: &'a Cloud<'a>,
        path_b: &'a Path,
        ends: &Ends,
        normal: DVec3,
        now: f64,
    ) -> Self {
        let mut between = Self {
            a,
            b,
            path_a,
            path_b,
            direction: Direction::Fixed(normal),
            face: DVec3::ZERO,
        };
        let Ends {
            count,
            a: ia,
            b: ib,
        } = *ends;
        let count = usize::from(count).clamp(1, 3);
        let (ia, of_a) = different([ia[0], ia[1], ia[2]], count);
        let (ib, of_b) = different([ib[0], ib[1], ib[2]], count);
        let (place_a, place_b) = (path_a.at(now), path_b.at(now));
        if of_a == 3 || of_b == 3 {
            let (of, i, place) = if of_a == 3 {
                (a, ia, place_a)
            } else {
                (b, ib, place_b)
            };
            let [p, q, r] = [of.point(i[0]), of.point(i[1]), of.point(i[2])];
            let up = (q - p).cross(r - p);
            let length = up.length();
            if length <= 1e-10 * (q - p).length() * (r - p).length() {
                return between;
            }
            // Always from the first to the second.
            let side = place.way(up).dot(normal);
            let up = up * (1f64.copysign(side) / length);
            between.face = (p + q + r) * (1.0 / 3.0);
            between.direction = if of_a == 3 {
                Direction::OfA(up)
            } else {
                Direction::OfB(up)
            };
        } else if of_a == 2 && of_b == 2 {
            let edge_a = edge(a, ia);
            let mut edge_b = edge(b, ib);
            let cross = |a: &Place, b: &Place, eb| a.way(edge_a).cross(b.way(eb));
            let across = cross(&place_a, &place_b, edge_b);
            // Edges side by side have no direction of their own.
            let least = if count == 2 { 0.05 } else { 0.005 };
            if across.length() < least {
                return between;
            }
            if across.dot(normal) < 0.0 {
                edge_b = -edge_b;
            }
            // They must not pass over each other until the end, where the direction would turn around.
            let end = cross(&path_a.at(1.0), &path_b.at(1.0), edge_b);
            if end.dot(normal) > 0.0 {
                between.direction = Direction::Edges(edge_a, edge_b);
            }
        }
        between
    }

    #[inline(always)]
    fn way(&self, a: &Place, b: &Place) -> DVec3 {
        match self.direction {
            Direction::Fixed(way) => way,
            Direction::OfA(way) => a.way(way),
            Direction::OfB(way) => b.way(way),
            Direction::Edges(ea, eb) => {
                let way = a.way(ea).cross(b.way(eb));
                way * (1.0 / way.length())
            }
        }
    }

    /// The least that any two of their points are apart at a moment, and which two.
    #[inline(always)]
    fn least<W: Wide>(&self, part: f64) -> (f64, [DVec3; 2]) {
        let (a, b) = (self.path_a.at(part), self.path_b.at(part));
        let way = self.way(&a, &b);
        let end_a = match self.direction {
            Direction::OfA(_) => self.face,
            _ => self.a.point(self.a.farthest::<W>(a.way_in(way))),
        };
        let end_b = match self.direction {
            Direction::OfB(_) => self.face,
            _ => self.b.point(self.b.farthest::<W>(b.way_in(-way))),
        };
        ((b.point(end_b) - a.point(end_a)).dot(way), [end_a, end_b])
    }

    /// How far these two points are apart at a moment.
    #[inline(always)]
    fn of(&self, [end_a, end_b]: [DVec3; 2], part: f64) -> f64 {
        let (a, b) = (self.path_a.at(part), self.path_b.at(part));
        (b.point(end_b) - a.point(end_a)).dot(self.way(&a, &b))
    }

    /// When the two points are `gap` apart, between a moment when they are farther and one when they are
    /// closer. By turns it guesses that they move evenly and takes the middle, so it always gets there.
    #[inline(always)]
    fn cut(
        &self,
        ends: [DVec3; 2],
        [mut before, mut after]: [f64; 2],
        [mut far, mut close]: [f64; 2],
        gap: f64,
        slack: f64,
    ) -> f64 {
        for i in 0..MOST_CUTS {
            let part = if i % 2 == 0 {
                before + (gap - far) * (after - before) / (close - far)
            } else {
                0.5 * (before + after)
            };
            let now = self.of(ends, part);
            if (now - gap).abs() <= slack {
                return part;
            }
            if now > gap {
                (before, far) = (part, now);
            } else {
                (after, close) = (part, now);
            }
        }
        before
    }
}

/// Something that a fast body would have passed through.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stop {
    pub body: u32,
    /// The collider of the body that met something, and what it met.
    pub collider: u32,
    pub against: u32,
    /// How much of the step's way it went.
    pub part: f32,
    /// Of length one, from what it met to the body.
    pub normal: Vec3,
    pub point: Vec3,
    /// An end of it is in there and spins further in, so that it cannot be left to contacts.
    pub pokes: bool,
    /// Its middle is as close as it may get. It stays where it is but goes on turning, or a needle that came
    /// down on its end would never lie down.
    pub turns: bool,
}

/// Some of the fast bodies, for one thread, and what stops them.
#[derive(Debug, Clone, Default)]
struct Share {
    from: usize,
    to: usize,
    stops: Vec<Stop>,
    triangles: Vec<u32>,
    floors: Floors,
}

/// What [`stop_fast`] keeps between steps, so that it does not ask for memory in each.
#[derive(Debug, Clone, Default)]
pub struct Scratch {
    shares: Vec<Share>,
    stops: Vec<Stop>,
    /// What moved together with a limb.
    moved: Vec<u32>,
    lifts: Vec<Lift>,
    groups: Groups,
}

impl Scratch {
    /// What the last [`stop_fast`] moved because something it hangs together with met something.
    pub fn moved(&self) -> &[u32] {
        &self.moved
    }
}

/// Bodies that joints tie together, each found once however many of it met something.
#[derive(Debug, Clone, Default)]
struct Groups {
    all: Vec<Group>,
    /// One group after the other.
    members: Vec<u32>,
    /// For each body which group it is in, or [`NONE`].
    of: Vec<u32>,
}

#[derive(Debug, Clone)]
struct Group {
    members: Range<usize>,
    /// The first moment at which any of it met something that it did not lie on.
    part: f32,
    lift: Vec3,
    /// How much of that is by what does not give way.
    firm: Vec3,
}

impl Groups {
    fn clear(&mut self, bodies: usize) {
        for body in self.members.drain(..) {
            self.of[body as usize] = NONE;
        }
        self.all.clear();
        if self.of.len() < bodies {
            self.of.resize(bodies, NONE);
        }
    }

    /// The one with this body: all that move and that joints tie to it.
    fn with(&mut self, body: u32, bodies: &[Body], joints: &[Joint]) -> &mut Group {
        if self.of[body as usize] == NONE {
            let number = self.all.len() as u32;
            let from = self.members.len();
            self.of[body as usize] = number;
            self.members.push(body);
            let mut next = from;
            while let Some(&one) = self.members.get(next) {
                next += 1;
                for &joint in &bodies[one as usize].joints {
                    let [a, b] = joints[joint as usize].bodies;
                    let other = if a == one { b } else { a };
                    if other != NONE
                        && self.of[other as usize] == NONE
                        && bodies[other as usize].kind == Kind::Dynamic
                        && bodies[other as usize].is_awake()
                    {
                        self.of[other as usize] = number;
                        self.members.push(other);
                    }
                }
            }
            self.all.push(Group {
                members: from..self.members.len(),
                part: f32::INFINITY,
                lift: Vec3::ZERO,
                firm: Vec3::ZERO,
            });
        }
        &mut self.all[self.of[body as usize] as usize]
    }
}

/// How far from a plane the middle of a limb has to stay.
#[derive(Debug, Clone)]
struct Lift {
    body: u32,
    /// In the body.
    middle: Vec3,
    least: f32,
    normal: Vec3,
    /// What it lies on does not give way.
    firm: bool,
}

/// So many bodies go to a thread at once.
const GRAIN: usize = 8;
/// A shape is fast if a point of it moved more than this part of its inner radius.
const FAST_PART: f32 = 0.5;
/// What would sink in no deeper than this part of its inner radius, or than the other, is left to contacts.
const LITTLE_PART: f64 = 0.2;
const LITTLE: f64 = 2.0 * SLOP as f64;
/// No end of what spins gets deeper into something thin than this.
const POKES: f64 = 0.02;
/// So many times in a part of its way somebody looks how deep an end is behind a triangle.
const LOOKS: u32 = 8;
/// What runs into something at no more than this angle (its sine) is not stopped by it, only turned.
pub(crate) const GRAZES: f64 = 0.25;
/// The middle of a shape goes no further towards something that is as close as this already.
const CLOSEST: f64 = 0.25 * SLOP as f64;
/// Contacts may let things down by up to about this much.
const SAGS: f64 = 0.2 * SLOP as f64;

impl Sweep {
    /// The most that any point within `radius` of the centre moves.
    fn moves(&self, radius: f32) -> f32 {
        self.centres[0].distance(self.centres[1]) + self.turns_by() * radius
    }

    /// The most that turning moves what is one away from the centre.
    fn turns_by(&self) -> f32 {
        let [p, q] = self.turns;
        // The sine of half the angle, from what the turn from one to the other is.
        let by = p.conjugate() * q;
        2.0 * (by.x * by.x + by.y * by.y + by.z * by.z).sqrt()
    }
}

/// What [`stop_fast`] works on.
pub struct Stopping<'a, 't> {
    pub team: &'a mut Team<'t>,
    pub step: &'a Step,
    pub bodies: &'a mut [Body],
    /// Indices of those with [`flag::FAST`].
    pub fast: &'a [u32],
    pub colliders: &'a [Collider],
    /// What the bodies lay on when the step began.
    pub contacts: &'a [Contact],
    pub joints: &'a [Joint],
    pub broad: &'a Broad,
}

/// Goes through the bodies in `fast` that the last step may have moved through something and puts those
/// that it did back to the moment at which they met it. Gives what stopped them, in the order of `fast`.
///
/// All are held against what stands. Those with [`flag::BULLET`] are also held against what moves,
/// where that is at the end of the step: stop the others first and tell `broad` their boxes, then come
/// with the bullets. `keep` says of two colliders, the lower number first, whether they meet at all; filters
/// and sensors are looked at here.
///
/// What a body touches already does not stop it, or nothing could slide along the ground; contacts take
/// care of that. But the middle of a shape never gets to the other side of anything.
///
/// What hangs together on joints stays together: see [`lies_on`].
pub fn stop_fast<'s>(
    stopping: Stopping,
    keep: impl Fn(&[Body], u32, u32) -> bool + Sync,
    scratch: &'s mut Scratch,
) -> &'s [Stop] {
    let Stopping {
        team,
        step,
        bodies,
        fast,
        colliders,
        contacts,
        joints,
        broad,
    } = stopping;
    let count = fast.len().div_ceil(GRAIN);
    if scratch.shares.len() < count {
        scratch.shares.resize_with(count, Share::default);
    }
    let shares = &mut scratch.shares[..count];
    for (i, share) in shares.iter_mut().enumerate() {
        share.from = i * GRAIN;
        share.to = (share.from + GRAIN).min(fast.len());
        share.stops.clear();
    }
    let seen: &[Body] = bodies;
    team.change(shares, 1, |share| {
        for &body in &fast[share.from..share.to] {
            let around = Around {
                bodies: seen,
                colliders,
            };
            (share.floors).find(&seen[body as usize], around, contacts);
            let (floors, triangles) = (&share.floors, &mut share.triangles);
            let stop = first_stop(body, around, broad, &keep, floors, triangles);
            share.stops.extend(stop);
        }
    });
    scratch.stops.clear();
    scratch.moved.clear();
    scratch.lifts.clear();
    for share in shares {
        scratch.stops.extend_from_slice(&share.stops);
    }
    let Scratch {
        stops,
        moved,
        lifts,
        groups,
        ..
    } = scratch;
    let stops = &*stops;
    groups.clear(bodies.len());
    for stop in stops {
        let hangs = !bodies[stop.body as usize].joints.is_empty();
        if hangs && lies_on(stop, bodies, contacts) {
            let other = colliders[stop.against as usize].body;
            groups.with(stop.body, bodies, joints);
            if groups.of[other as usize] == groups.of[stop.body as usize] {
                // A figure cannot be lifted by its own leg. The two are held apart by their contact.
                continue;
            }
            let body = &bodies[stop.body as usize];
            let middle = middle_of(&colliders[stop.collider as usize].shape);
            lifts.push(Lift {
                body: stop.body,
                middle,
                least: Way::of(body).at(stop.part).point(middle).dot(stop.normal),
                normal: stop.normal,
                firm: bodies[other as usize].kind != Kind::Dynamic,
            });
            continue;
        }
        if hangs {
            let group = groups.with(stop.body, bodies, joints);
            group.part = group.part.min(stop.part);
        } else {
            let body = &mut bodies[stop.body as usize];
            let to = body.pose.turn;
            put_back(body, stop.part, step);
            let middle = middle_of(&colliders[stop.collider as usize].shape);
            // Only what turns about its middle leaves that where it is.
            if stop.turns && middle.distance(body.local_centre) < 0.01 * body.inner {
                turn_on(body, to);
            }
        }
        bodies[stop.body as usize].flags |= flag::STOPPED;
    }
    // All that hangs together goes back to the first moment at which any of it met something, or the
    // joints between what is put back and what is not would open.
    for group in groups.all.iter().filter(|group| group.part <= 1.0) {
        for &body in &groups.members[group.members.clone()] {
            put_back(&mut bodies[body as usize], group.part, step);
        }
    }
    for lift in &*lifts {
        let now = bodies[lift.body as usize].pose.point(lift.middle);
        let group = groups.with(lift.body, bodies, joints);
        let by = lift.least - (now + group.lift).dot(lift.normal);
        if by > 0.0 {
            group.lift += lift.normal * by;
            if lift.firm {
                group.firm += lift.normal * by;
            }
        }
    }
    for group in &groups.all {
        let lifted = group.lift != Vec3::ZERO;
        let members = &groups.members[group.members.clone()];
        if lifted {
            // Something loose is pushed away by the contact, which leaves both together the momentum
            // that they have.
            let firm = group.firm.length();
            let dir = group.firm * if firm > 0.0 { 1.0 / firm } else { 0.0 };
            for &body in members {
                let body = &mut bodies[body as usize];
                body.pose.at += group.lift;
                body.centre += group.lift;
                let enters = body.velocity.dot(dir);
                if enters < 0.0 {
                    body.velocity -= dir * enters;
                }
            }
        }
        if lifted || group.part <= 1.0 {
            moved.extend_from_slice(members);
        }
    }
    // What hangs on a joint never pokes, so each of these lies where it was when it struck.
    for stop in stops.iter().filter(|stop| stop.pokes) {
        let against = &bodies[colliders[stop.against as usize].body as usize];
        let speed = against.velocity + against.spin.cross(stop.point - against.centre);
        hold_up(&mut bodies[stop.body as usize], stop, speed, step);
    }
    stops
}

/// Whether a limb touched what stopped it before the step already. Then it is not put back in time: one
/// with much weight on it is stopped in every step, and a figure put back in every step would stand
/// still in time and weigh nothing, so it would glide over the ground as over ice. Instead the figure is
/// lifted by as much as the middle of the limb went in.
fn lies_on(stop: &Stop, bodies: &[Body], contacts: &[Contact]) -> bool {
    let body = &bodies[stop.body as usize];
    let pair = [stop.collider, stop.against];
    body.contacts.iter().any(|&index| {
        let contact = &contacts[index as usize];
        contact.flags & contact::flag::TOUCHING != 0
            && pair.iter().all(|one| contact.colliders.contains(one))
    })
}

fn put_back(body: &mut Body, part: f32, step: &Step) {
    let way = Way::of(body);
    let then = body.pose.turn;
    body.pose = way.at(part);
    // It spins as before as it sees it itself. Left as it was in the world, a stick that lies another
    // way now would have another energy, up to a hundred times as much.
    let spin = (body.pose.turn * then.conjugate()).rotate_vec(body.spin);
    body.spin = free(spin, (body.flags & flag::LOCKED) >> 3);
    body.centre = way.whole.centre(part);
    body.whole_turns = 0;
    let inertia = crate::math::outside(body.pose.turn, &body.local_inverse_inertia);
    body.inverse_inertia = free_to_turn(inertia, body.flags);
    // It fell for a shorter time than gravity pulled.
    let longer = step.gravity * (body.gravity_scale * (1.0 - part) * step.dt);
    body.velocity = at_most(body.velocity - longer, step.most_speed);
}

/// Turns it to where it would lie at the end of the step, about its centre.
fn turn_on(body: &mut Body, to: Quat) {
    let spin = (to * body.pose.turn.conjugate()).rotate_vec(body.spin);
    body.spin = free(spin, (body.flags & flag::LOCKED) >> 3);
    body.pose.turn = to;
    body.pose.at = body.centre - to.rotate_vec(body.local_centre);
    let inertia = crate::math::outside(to, &body.local_inverse_inertia);
    body.inverse_inertia = free_to_turn(inertia, body.flags);
}

/// Takes away how fast the end of a body that pokes into something goes further in.
///
/// Contacts push what turns far in a substep for how it lies after that, or it would get energy from
/// nowhere. If its end is out again by then, they leave its spin as it was, and it would come round
/// again and again. Here it lies as it does when it strikes, so the blow is right, and as it does not
/// bounce it only ever takes energy.
fn hold_up(body: &mut Body, stop: &Stop, speed: Vec3, step: &Step) {
    let arm = stop.point - body.centre;
    let enters = (speed - body.velocity - body.spin.cross(arm)).dot(stop.normal);
    if enters <= 0.0 {
        return;
    }
    let lever = arm.cross(stop.normal);
    let turns = body.inverse_inertia.mul_vec3(lever);
    let moves = free(stop.normal * body.inverse_mass, body.flags & flag::LOCKED);
    let gives = moves.dot(stop.normal) + turns.dot(lever);
    if gives > 0.0 {
        let push = enters / gives;
        body.velocity = at_most(body.velocity + moves * push, step.most_speed);
        body.spin += turns * push;
    }
}

fn first_stop(
    index: u32,
    around: Around,
    broad: &Broad,
    keep: &impl Fn(&[Body], u32, u32) -> bool,
    floors: &Floors,
    triangles: &mut Vec<u32>,
) -> Option<Stop> {
    let way = Way::of(&around.bodies[index as usize]);
    (0..way.parts).find_map(|i| {
        let mut stop = stop_in_part(index, (&way, i), around, broad, keep, floors, triangles)?;
        stop.part = (i as f32 + stop.part) / way.parts as f32;
        Some(stop)
    })
}

fn stop_in_part(
    index: u32,
    (way, part): (&Way, u32),
    Around { bodies, colliders }: Around,
    broad: &Broad,
    keep: &impl Fn(&[Body], u32, u32) -> bool,
    floors: &Floors,
    triangles: &mut Vec<u32>,
) -> Option<Stop> {
    let body = &bodies[index as usize];
    let bullet = body.flags & flag::BULLET != 0;
    let held = !body.joints.is_empty();
    let sweep = way.part(part);
    let ends = [0.0, 1.0].map(|part| sweep.at(part));
    let mut first: Option<Stop> = None;
    for &own in &body.colliders {
        let collider = &colliders[own as usize];
        let bounds = collider.shape.bounds();
        let far = (bounds.min - body.local_centre).abs();
        let far = far.max((bounds.max - body.local_centre).abs()).length();
        // Surfaces are never pushed, so none of them comes here.
        let Some(mover) = Mover::new(&collider.shape, (way, part), floors, held) else {
            continue;
        };
        let slow = !bullet && way.parts == 1 && sweep.moves(far) <= FAST_PART * mover.inner;
        if collider.sensor || slow {
            continue;
        }
        let area = boxed(bounds, &ends[0]).union(boxed(bounds, &ends[1]));
        let area = area.expand(2.0 * SLOP);
        let [stands, itself, pushed] = broad.trees();
        let trees = [stands, itself, pushed];
        for tree in &trees[..if bullet { 3 } else { 1 }] {
            tree.overlapping(&area, |other| {
                let against = &colliders[other as usize];
                if against.body == index
                    || against.sensor
                    || !against.filter.lets(&collider.filter)
                    || !keep(bodies, own.min(other), own.max(other))
                {
                    return true;
                }
                let most = first.map_or(1.0, |stop| stop.part);
                let place = Sweep::still(&bodies[against.body as usize].pose);
                if let Some(hit) = mover.meets(&against.shape, &place, &area, most, triangles) {
                    // The lower number of two that are met at once, whatever the tree looks like.
                    let better = first.is_none_or(|stop| {
                        hit.part < stop.part || hit.part == stop.part && other < stop.against
                    });
                    if better {
                        first = Some(Stop {
                            body: index,
                            collider: own,
                            against: other,
                            part: hit.part,
                            normal: hit.normal,
                            point: hit.point,
                            pokes: hit.pokes,
                            turns: hit.turns,
                        });
                    }
                }
                true
            });
        }
    }
    first
}

pub(crate) fn middle_of(shape: &Shape) -> Vec3 {
    match shape {
        Shape::Sphere(s) => s.centre,
        Shape::Capsule(c) => (c.a + c.b) * 0.5,
        Shape::Hull(h) => h.centre,
        Shape::Large(h) => h.centre,
        Shape::Round(r) => r.hull.centre,
        Shape::Mesh { .. } | Shape::Height(_) => shape.bounds().center(),
    }
}

/// How far a shape reaches behind a plane.
fn deepest(cloud: &Cloud, place: &Place, point: DVec3, normal: DVec3) -> f64 {
    let points = (0..cloud.count()).map(|i| place.point(cloud.point(i as u16)));
    let deep = points.map(|p| (point - p).dot(normal));
    deep.fold(f64::NEG_INFINITY, f64::max) + f64::from(cloud.radius)
}

/// How far the second of two points is behind the face of something through which the way from the first
/// to it goes in, and which way that face looks. `None` if nothing is between them.
fn behind(other: &Cloud, [from, to]: [DVec3; 2]) -> Option<(f64, DVec3)> {
    let way = to - from;
    let (part, normal) = other.enters(from, way)?;
    (part > 0.0 && part < 1.0).then(|| ((part - 1.0) * way.dot(normal), normal))
}

/// A shape on its way.
struct Mover<'a> {
    cloud: Cloud<'a>,
    path: Path,
    /// The whole way, and which part of it `path` is.
    way: &'a Way,
    part: u32,
    /// Its middle, and where that begins and ends.
    middle: Vec3,
    middles: [DVec3; 2],
    /// Radius of a ball about the middle that is all inside, and of one that has all inside.
    inner: f32,
    outer: f32,
    /// The most that turning alone moves any of its points.
    turned: f64,
    floors: &'a Floors,
    /// Whether it hangs on a joint.
    held: bool,
}

impl<'a> Mover<'a> {
    fn new(
        shape: &'a Shape,
        (way, part): (&'a Way, u32),
        floors: &'a Floors,
        held: bool,
    ) -> Option<Self> {
        let middle = middle_of(shape);
        let sweep = way.part(part);
        let path = Path::from(&sweep);
        let (inner, outer) = shape.inner_and_outer(middle);
        Some(Self {
            cloud: Cloud::of(shape)?,
            middles: [0.0, 1.0].map(|part| path.at(part).point(middle.into())),
            path,
            way,
            part,
            middle,
            inner,
            outer,
            turned: f64::from(sweep.turns_by() * outer) * f64::from(way.parts - part),
            floors,
            held,
        })
    }

    /// The first moment before `most` at which it would go into something that stays where `place` says.
    /// `area` has all of its way inside.
    fn meets(
        &self,
        other: &Shape,
        place: &Sweep,
        area: &Aabb,
        most: f32,
        triangles: &mut Vec<u32>,
    ) -> Option<Impact> {
        let path = Path::from(place);
        if let Some(other) = Cloud::of(other) {
            return self.meets_convex(&other, &path, most);
        }
        let from_there = place.at(0.0).seen(&Pose::IDENTITY);
        let there = path.at(0.0);
        let middles = self.middles.map(|m| there.point_in(m));
        let reach = f64::from(self.outer) + 2.0 * f64::from(SLOP);
        let mut first: Option<Impact> = None;
        Surface::of(other)?.each_triangle(&boxed(*area, &from_there), triangles, |_, corners| {
            let [a, b, c] = corners.map(DVec3::from);
            let up = (b - a).cross(c - a);
            let up = up * (1.0 / up.length());
            let [begins, ends] = middles.map(|m| (m - a).dot(up));
            // From behind there is nothing, and who stays far in front does not meet it.
            if begins < 0.0 || begins.min(ends) > reach {
                return;
            }
            let (corner, front) = (there.point(a), there.way(up));
            let gentle = self.held || begins - ends + self.turned < self.little();
            if gentle && self.left_to_contacts([begins, ends], corner, front, 0.0) {
                return;
            }
            let most = first.map_or(most, |hit| hit.part);
            let hit = self.meets_convex(&Cloud::triangle(corners), &path, most);
            if let Some(hit) = hit
                && first.is_none_or(|first| hit.part < first.part)
            {
                first = Some(hit);
            }
        });
        first
    }

    /// Whether contacts can deal with it although it sinks into what lies behind a plane, `thick` deep,
    /// so that it need not stop and lose the rest of the step. `ways` is how far in front its middle
    /// begins and ends.
    ///
    /// Its middle has to end well in front. And it slides along, or no end of it comes out at the back:
    /// contacts would push it out again, but a door must not be seen through a wall for a moment, nor
    /// touch what is behind.
    fn left_to_contacts(&self, ways: [f64; 2], point: DVec3, normal: DVec3, thick: f64) -> bool {
        let ([begins, ends], inner) = (ways, f64::from(self.inner));
        let core = 0.5 * inner;
        ends > core && (begins - ends < core || self.deepest(point, normal) <= thick.max(inner))
    }

    /// Where it is at the end of this part of its way and of each later one: what is let in now is held
    /// up later only by its middle.
    fn ends(&self) -> impl Iterator<Item = Place> {
        let later = (self.part + 1..self.way.parts).map(|i| Path::from(&self.way.part(i)).at(1.0));
        std::iter::once(self.path.at(1.0)).chain(later)
    }

    /// How far it reaches behind a plane at one of its ends.
    fn deepest(&self, point: DVec3, normal: DVec3) -> f64 {
        let deep = self
            .ends()
            .map(|place| deepest(&self.cloud, &place, point, normal));
        deep.fold(f64::NEG_INFINITY, f64::max)
    }

    /// What sinks in no deeper than this is left to contacts.
    fn little(&self) -> f64 {
        LITTLE.max(LITTLE_PART * f64::from(self.inner))
    }

    /// Whether it goes on although it met something. What is free only does so
    /// if it sinks in little or runs along: nobody wants to see things land in the ground.
    ///
    /// Putting back a body on a joint opens the joint, and one that hangs together with others is seldom
    /// deep in for long, so for that it is enough if contacts can deal with it.
    fn goes_on(&self, hit: &Impact, other: &Cloud, there: &Place) -> bool {
        let (point, normal) = (DVec3::from(hit.point), DVec3::from(hit.normal));
        // Where a round shape is thickest does not matter, so it counts how far its core gets.
        let from = point + normal * f64::from(self.cloud.radius);
        let then = self.path.at(hit.part.into()).point_in(from);
        let gentle = self.ends().all(|end| {
            let way = end.point(then) - from;
            let sinks = -way.dot(normal);
            sinks < self.little() || sinks < GRAZES * way.length()
        });
        // Whatever is met is all behind the plane through the point.
        let ways = self.middles.map(|m| (m - point).dot(normal));
        let thick = deepest(other, there, point, normal);
        if !self.held && other.count() != 3 && self.deepest(point, normal) > thick + POKES {
            return false;
        }
        (self.held || gentle) && self.left_to_contacts(ways, point, normal, thick)
    }

    /// Whether what it met is only the end of the next tile of the ground, which is not in the way.
    fn is_hidden(&self, hit: &Impact, other: &Cloud, there: &Place) -> bool {
        let corners = (0..other.count()).map(|i| there.point(other.point(i as u16)));
        let (point, normal) = (DVec3::from(hit.point), DVec3::from(hit.normal));
        // The point is half way between the two, and only what is not round stops before they touch.
        let radii = f64::from(other.radius) + f64::from(self.cloud.radius);
        let point = point - normal * (0.5 * (f64::from(SLOP) - radii).max(0.0));
        let then = self.path.at(hit.part.into()).point_in(point);
        let end = self.path.at(1.0).point(then);
        (self.floors).hide(point, end, normal, corners, other.radius.into())
    }

    fn meets_convex(&self, other: &Cloud, place: &Path, most: f32) -> Option<Impact> {
        let radii = f64::from(other.radius) + f64::from(self.cloud.radius);
        let slop = f64::from(SLOP);
        let gap = [slop.max(radii), 0.25 * slop];
        let there = place.at(0.0);
        let hit = meet(other, place, &self.cloud, &self.path, most.into(), gap)?;
        if hit.part > 0.0 && !self.is_hidden(&hit, other, &there) {
            if !self.goes_on(&hit, other, &there) {
                return Some(hit);
            }
            // A triangle has no back at which too much would come out, so its depth is looked at here.
            let thin = other.count() == 3;
            return thin.then(|| self.pokes(other, place, most)).flatten();
        }
        // They touch already, or would not. Then at least the middle must stay on its side, and who
        // lies on one end can still come down on the other.
        let middle = self.middle_meets(other, place, most);
        let most = middle.map_or(most, |hit| hit.part);
        let down = self.comes_down(other, place, most).or(middle);
        let most = down.map_or(most, |hit| hit.part);
        self.pokes(other, place, most).or(down)
    }

    /// The first moment at which an end of it is too deep in something that is between that end and the
    /// middle. Whoever touches is left to contacts, but those are worked out for where it was when
    /// the step began: what spins fast has its ends through a thin wall before they notice.
    fn pokes(&self, other: &Cloud, place: &Path, most: f32) -> Option<Impact> {
        let moves = self.middles[0].distance(self.middles[1]) + self.turned;
        if self.held || moves < self.little() {
            return None;
        }
        let spins = self.turned >= self.little();
        let there = place.at(0.0);
        let mut first: Option<Impact> = None;
        for i in 0..self.cloud.count() {
            let corner = self.cloud.point(i as u16);
            let deep = |part: f64| {
                let own = self.path.at(part);
                let ends = [own.point(self.middle.into()), own.point(corner)];
                behind(other, ends.map(|p| there.point_in(p)))
            };
            let least = (POKES - f64::from(self.cloud.radius)).max(0.0);
            // What is deep in already must not get deeper. Few are, so it is only asked when it matters.
            let mut limit = None;
            let most = f64::from(first.map_or(most, |hit| hit.part));
            // What goes in through one triangle may be behind the next by the end, so with those somebody
            // looks on the way too. What only slides and sinks a little into the ground is for contacts,
            // unless it comes out at the back.
            let sheet = other.count() == 3;
            let looks = if sheet { LOOKS } else { 1 };
            let begins = self.path.at(0.0).point(corner);
            let too_deep = (1..=looks).find_map(|i| {
                let part = most * f64::from(i) / f64::from(looks);
                let (now, normal) = deep(part).filter(|deep| deep.0 > least)?;
                let limit =
                    *limit.get_or_insert_with(|| deep(0.0).map_or(least, |deep| deep.0.max(least)));
                if now <= limit {
                    return None;
                }
                let (end, up) = (self.path.at(part).point(corner), there.way(normal));
                let face = end + up * now;
                let counts = if sheet {
                    let way = end - begins;
                    (spins && i == looks) || -way.dot(up) > GRAZES * way.length()
                } else {
                    spins || now > deepest(other, &there, face, up) + limit
                };
                counts.then_some((part, face, up, normal, limit))
            });
            let Some((then, face, up, mut normal, limit)) = too_deep else {
                continue;
            };
            // It may have gone in through the triangle next to this one, so the face counts as if it
            // had no end, unless it was behind that from the beginning.
            let below = |part: f64| (face - self.path.at(part).point(corner)).dot(up);
            let flat = below(0.0) <= limit;
            let (mut before, mut after) = (0.0, then);
            for _ in 0..12 {
                let part = 0.5 * (before + after);
                let now = if flat {
                    Some((below(part), normal))
                } else {
                    deep(part)
                };
                match now {
                    Some((now, face)) if now > limit => (after, normal) = (part, face),
                    _ => before = part,
                }
            }
            first = Some(Impact {
                part: before as f32,
                normal: there.way(normal).into(),
                point: self.path.at(before).point(corner).into(),
                pokes: true,
                turns: false,
            });
        }
        first
    }

    fn middle_meets(&self, other: &Cloud, place: &Path, most: f32) -> Option<Impact> {
        let middle = Cloud::ball(self.middle, 0.0);
        let start = place.at(0.0).seen(&self.path.at(0.0));
        let near = cores(other, &middle, &start, &mut Ends::default(), f64::INFINITY);
        let free = near.gap - f64::from(other.radius);
        if free <= 0.0 {
            return None;
        }
        // What is as thin as a card lies with its middle nearly on the ground, and a part of a millimetre
        // lower than it should.
        let inner = f64::from(self.inner);
        let core = 0.5 * inner * (inner / SAGS).min(1.0);
        let close = core.min(0.5 * free);
        let gap = [close + f64::from(other.radius), 0.25 * close];
        let mut hit = meet(other, place, &middle, &self.path, most.into(), gap)?;
        if free < CLOSEST.min(core) {
            // What lies on a sheet is pushed out again to the side it was on, on whatever side its middle is
            // by rounding.
            let way = self.middles[1] - self.middles[0];
            let normal = DVec3::from(hit.normal);
            let out = |up: DVec3| way.dot(up) > 0.0 && up.dot(normal).abs() > 0.9;
            if other.count() == 3 && self.floors.normals().any(out) {
                return None;
            }
            // Going half of what is left again and again would end on it, once rounded.
            (hit.part, hit.turns) = (0.0, true);
        }
        Some(hit)
    }

    /// The first moment at which a corner that does not touch from the beginning turns into something,
    /// if contacts alone could not hold it.
    fn comes_down(&self, other: &Cloud, place: &Path, most: f32) -> Option<Impact> {
        if self.held || self.turned < self.little() {
            return None;
        }
        let there = place.at(0.0);
        let begins = self.path.at(0.0);
        // When the step began. Contacts know nothing of a corner that came near in an earlier part.
        let began = Path::from(&self.way.part(0)).at(0.0);
        // What stays in front of a plane before the other does not go in.
        let (face, up) = if other.count() == 3 {
            let [a, b, c] = [0, 1, 2].map(|i| there.point(other.point(i)));
            let up = (b - a).cross(c - a);
            (a, up * (1.0 / up.length()))
        } else {
            let (seen, nothing) = (there.seen(&begins), &mut Ends::default());
            let near = cores(other, &self.cloud, &seen, nothing, f64::INFINITY);
            if near.gap <= 0.0 {
                return None;
            }
            (there.point(near.a), there.way(near.normal))
        };
        let (radius, slop) = (f64::from(self.cloud.radius), f64::from(SLOP));
        let radii = radius + f64::from(other.radius);
        let mut first: Option<Impact> = None;
        for i in 0..self.cloud.count() {
            let corner = self.cloud.point(i as u16);
            let in_front = |p: Place| (p.point(corner) - face).dot(up) - radii;
            if in_front(began) <= 1.5 * slop
                || self.ends().all(|end| in_front(end) > -self.little())
            {
                continue;
            }
            let ball = Cloud::ball(corner.into(), self.cloud.radius);
            let gap = [slop.max(radii), 0.25 * slop];
            let most = first.map_or(most, |hit| hit.part);
            let hit = meet(other, place, &ball, &self.path, most.into(), gap);
            let stops = |hit: &Impact| {
                (hit.part > 0.0 || self.part > 0)
                    && !self.goes_on(hit, other, &there)
                    && !self.is_hidden(hit, other, &there)
            };
            first = hit.filter(stops).or(first);
        }
        first
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::body::Kind;
    use crate::distance::tests::{corners_only, turn};
    use crate::distance::{cores, distance};
    use crate::hull::Hull;
    use crate::surface::{Height, Mesh};
    use crate::team::with;
    use crate::tree::tests::Dice;
    use threads::Pool;

    #[test]
    fn straight_and_simple() {
        let cube = Hull::cube(Vec3::splat(0.5)).expect("a box");
        let (wall, ball) = (Cloud::hull(&cube), Cloud::ball(Vec3::ZERO, 0.25));
        let still = Sweep::still(&Pose::IDENTITY);
        let mut sweep = Sweep::still(&Pose::new(Vec3::X * 10.75, Quat::IDENTITY));
        sweep.centres[1] = Vec3::X * -9.25;
        let hit = time_of_impact(&wall, &still, &ball, &sweep, 1.0).expect("it goes through");
        assert!((hit.part - 0.5).abs() < 1e-4 && hit.normal.approx_eq(Vec3::X, 1e-6));
        assert!(hit.point.approx_eq(Vec3::X * 0.5, 2e-3));
        assert_eq!(time_of_impact(&wall, &still, &ball, &sweep, 0.49), None);
        // A box stops a hair before, as boxes rest that far apart.
        let hit = time_of_impact(&wall, &still, &wall, &sweep, 1.0).expect("it goes through");
        let gap = 9.75 - hit.part * 20.0;
        assert!((gap - SLOP).abs() <= 0.3 * SLOP, "{gap}");
        // The other way around it is the same moment.
        let back = time_of_impact(&ball, &sweep, &wall, &still, 1.0).expect("it goes through");
        assert!((back.part - 0.5).abs() < 1e-4 && back.normal.approx_eq(-Vec3::X, 1e-6));
        // Past it.
        sweep.centres = sweep.centres.map(|c| c + Vec3::Y * 0.76);
        assert_eq!(time_of_impact(&wall, &still, &ball, &sweep, 1.0), None);
        // Inside from the beginning.
        let hit = time_of_impact(&wall, &still, &ball, &still, 1.0).expect("one in the other");
        assert_eq!((hit.part, hit.normal), (0.0, Vec3::ZERO));
    }

    /// Any two that move and turn, looked at in a thousand moments.
    #[test]
    fn agrees_with_looking_at_every_moment() {
        let mut dice = Dice::new(21);
        let (mut met, mut missed, mut dips) = (0, 0, 0);
        for round in 0..1500 {
            let size = [1.0, 0.1][round % 2];
            let hulls = [1.0, size].map(|s| {
                let half = Vec3::splat(0.55 * s) + dice.vec(0.5 * s);
                if dice.below(2) == 0 {
                    Hull::cube(half).expect("a box")
                } else {
                    corners_only((0..10).map(|_| dice.vec(1.0) * half).collect())
                }
            });
            let clouds = [0, 1].map(|i| {
                let s = [1.0, size][i];
                match dice.below(5) {
                    0 => Cloud::ball(dice.vec(s), 0.5 * s),
                    1 => Cloud::line(dice.vec(s), dice.vec(s), 0.3 * s),
                    2 => Cloud::triangle([dice.vec(s), dice.vec(s), dice.vec(s)]),
                    _ => Cloud::hull(&hulls[i]),
                }
            });
            // Towards each other, most of them.
            let from = dice.vec(4.0);
            let ways = [[from, dice.vec(1.0)], [-from, dice.vec(1.0)]];
            let mut sweeps = ways.map(|centres| {
                let from = turn(&mut dice);
                let by = dice.vec(0.4);
                Sweep {
                    local_centre: dice.vec(0.3),
                    centres,
                    turns: [from, crate::math::turned(from, by)],
                }
            });
            if round % 5 == 0 {
                sweeps[0] = Sweep::still(&sweeps[0].at(0.0));
            }
            let [a, b] = clouds;
            let gap_at = |part: f64| {
                let (pa, pb) = (
                    Path::from(&sweeps[0]).at(part),
                    Path::from(&sweeps[1]).at(part),
                );
                cores(&a, &b, &pa.seen(&pb), &mut Ends::default(), f64::INFINITY).gap
            };
            let gap = f64::from(SLOP.max(a.radius + b.radius));
            let slop = f64::from(SLOP);
            let found = time_of_impact(&a, &sweeps[0], &b, &sweeps[1], 1.0);
            let until = found.map_or(1.0, |hit| f64::from(hit.part));
            let mut least = f64::INFINITY;
            for i in 0..1000 {
                least = least.min(gap_at(until * f64::from(i) / 1000.0));
            }
            match found {
                Some(hit) if hit.part == 0.0 => continue,
                Some(_) => {
                    met += 1;
                    let there = gap_at(until);
                    assert!(
                        (there - gap).abs() < 0.3 * slop,
                        "{round}: {there} for {gap}"
                    );
                }
                None => missed += 1,
            }
            // They were not closer before, but for a corner that dipped in while it turned.
            if least < gap - 0.3 * slop {
                dips += 1;
                assert!(gap - least < 0.05, "{round}: {least} for {gap}");
            }
        }
        assert!(met > 250 && missed > 250, "{met} met, {missed} did not");
        assert!(dips * 50 < met, "{dips} dips of {met}");
    }

    /// Two triangles that creep past each other edge to edge, a hair farther apart than things rest. It
    /// takes many small steps along the way, and giving up halfway would stop what is free to go on.
    #[test]
    fn a_slow_near_miss_is_no_touch() {
        let v = Vec3::new;
        let a = Cloud::triangle([
            v(-0.85028267, 0.62485135, -0.8582865),
            v(-0.9850044, -0.036087275, 0.12938726),
            v(0.4399532, -0.03701985, 0.17756593),
        ]);
        let b = Cloud::triangle([
            v(0.77586186, 0.51335704, -0.9614917),
            v(-0.15557265, -0.60226226, 0.6817144),
            v(0.7213303, -0.4250157, 0.65213525),
        ]);
        let from = Sweep {
            local_centre: v(0.07335186, -0.07175274, 0.07616061),
            centres: [
                v(0.28906584, -0.7348013, -1.0226998),
                v(-0.039562464, 0.8450835, -0.3318559),
            ],
            turns: [
                Quat::new(0.04028206, -0.35472208, 0.93178254, 0.06580933),
                Quat::new(0.030538145, -0.19177535, 0.9496645, 0.24581908),
            ],
        };
        let to = Sweep {
            local_centre: v(-0.1325708, 0.19784477, 0.23448378),
            centres: [
                v(-0.28906584, 0.7348013, 1.0226998),
                v(0.93315196, 0.73213005, -0.71232057),
            ],
            turns: [
                Quat::new(0.30903354, -0.9473766, -0.07641289, 0.03371593),
                Quat::new(0.44225633, -0.87793, -0.0045211497, -0.18337832),
            ],
        };
        let (pa, pb) = (Path::from(&from), Path::from(&to));
        let least = (0..=10_000).map(|i| {
            let part = f64::from(i) / 10_000.0;
            let place = pa.at(part).seen(&pb.at(part));
            cores(&a, &b, &place, &mut Ends::default(), f64::INFINITY).gap
        });
        let least = least.fold(f64::INFINITY, f64::min);
        assert!(least > 1.5 * f64::from(SLOP), "{least}");
        assert_eq!(time_of_impact(&a, &from, &b, &to, 1.0), None);
    }

    /// Far away from zero it is as exact as the numbers of the poses.
    #[test]
    fn far_from_the_middle_of_the_world() {
        let cube = Hull::cube(Vec3::splat(0.5)).expect("a box");
        let far = Vec3::new(8000.0, -500.0, 3000.0);
        let still = Sweep::still(&Pose::new(far, Quat::IDENTITY));
        let mut sweep = Sweep::still(&Pose::new(far + Vec3::Y * 2.0, Quat::IDENTITY));
        sweep.centres[1].y -= 16.0;
        let cloud = Cloud::hull(&cube);
        let hit = time_of_impact(&cloud, &still, &cloud, &sweep, 1.0).expect("it falls on it");
        let pose = Pose::new(sweep.at(hit.part).at - far, Quat::IDENTITY);
        let gap = distance(&cloud, &cloud, &pose, &mut Ends::default()).gap;
        assert!((gap - SLOP).abs() < 0.3 * SLOP + 1e-3, "{gap}");
        assert!(hit.normal.approx_eq(Vec3::Y, 1e-6));
    }

    /// Bodies with one collider each, put together by hand.
    pub struct Scene {
        pub bodies: Vec<Body>,
        pub colliders: Vec<Collider>,
        pub broad: Broad,
        contacts: Vec<Contact>,
        joints: Vec<Joint>,
    }

    impl Scene {
        pub fn new() -> Self {
            Self {
                bodies: Vec::new(),
                colliders: Vec::new(),
                broad: Broad::new(),
                contacts: Vec::new(),
                joints: Vec::new(),
            }
        }

        pub fn add(&mut self, kind: Kind, shape: Shape, pose: Pose) -> usize {
            let index = self.bodies.len() as u32;
            let mass = shape.mass(1000.0);
            let (inner, outer) = shape.inner_and_outer(mass.centre);
            let fat = boxed(shape.bounds(), &pose).expand(0.05);
            let leaf = self.broad.insert(kind, fat, index);
            let centre = pose.point(mass.centre);
            let inverse = crate::math::invert_or_zero(&mass.inertia);
            self.bodies.push(Body {
                kind,
                flags: 0,
                generation: 0,
                awake: index,
                island: crate::NONE,
                pose,
                centre,
                local_centre: mass.centre,
                velocity: Vec3::ZERO,
                spin: Vec3::ZERO,
                force: Vec3::ZERO,
                torque: Vec3::ZERO,
                inverse_mass: 1.0 / mass.mass,
                local_inertia: mass.inertia,
                local_inverse_inertia: inverse,
                inverse_inertia: crate::math::outside(pose.turn, &inverse),
                gravity_scale: 1.0,
                linear_damping: 0.0,
                angular_damping: 0.0,
                last_centre: centre,
                last_turn: pose.turn,
                inner,
                roam: 0.0,
                outer,
                sleep_speed: 0.05,
                sleep_after: 0.5,
                still: 0.0,
                colliders: vec![index],
                contacts: Vec::new(),
                joints: Vec::new(),
                user: 0,
                axle: Default::default(),
                whole_turns: 0,
            });
            self.colliders.push(Collider {
                mass,
                shape,
                material: Default::default(),
                materials: Vec::new(),
                filter: Default::default(),
                body: index,
                generation: 0,
                sensor: false,
                leaf,
                fat,
                margin: 0.05,
                user: 0,
            });
            index as usize
        }

        /// Moves a body as a step without anything in its way would.
        fn fly(&mut self, i: usize, by: Vec3, spin: Vec3) {
            let body = &mut self.bodies[i];
            (body.last_centre, body.last_turn) = (body.centre, body.pose.turn);
            body.centre += by;
            body.pose.turn = crate::math::turned(body.pose.turn, spin);
            body.pose.at = body.centre - body.pose.turn.rotate_vec(body.local_centre);
        }

        fn stop(&mut self, pool: &Pool, fast: &[u32]) -> Vec<Stop> {
            let step = Step::new(1.0 / 60.0, 4, Vec3::Y * -10.0);
            with(pool, |team| {
                let stopping = Stopping {
                    team,
                    step: &step,
                    bodies: &mut self.bodies,
                    fast,
                    colliders: &self.colliders,
                    contacts: &self.contacts,
                    joints: &self.joints,
                    broad: &self.broad,
                };
                stop_fast(stopping, |_, _, _| true, &mut Scratch::default()).to_vec()
            })
        }
    }

    fn cube(half: Vec3) -> Shape {
        Shape::Hull(Hull::cube(half).expect("a box").into())
    }

    fn disc(radius: f32, half: f32) -> Shape {
        Shape::Hull(Hull::cylinder(radius, half, 24).expect("a disc").into())
    }

    fn at(x: f32, y: f32, z: f32) -> Pose {
        Pose::new(Vec3::new(x, y, z), Quat::IDENTITY)
    }

    /// A plate and a needle that go through a wall of 1 cm and end metres behind it, turned so that the
    /// edge that was closest seems to end exactly as far in front as things rest. Found by the rooms below.
    #[test]
    fn what_ends_far_behind_is_not_just_touching() {
        let v = Vec3::new;
        let wall = Hull::cube(v(4.01, 4.01, 0.005)).expect("a wall");
        let plate = Hull::cube(v(1.0, 0.3, 0.002)).expect("a plate");
        let needle = Hull::cube(v(0.005, 1.5, 0.005)).expect("a needle");
        let sweep = |centres, turns| Sweep {
            local_centre: Vec3::ZERO,
            centres,
            turns,
        };
        let plates = sweep(
            [
                v(3.9950001, -1.355513, 0.48124102),
                v(3.2669942, 7.0678744, -13.881707),
            ],
            [
                Quat::new(0.8084529, -0.288008, 0.48080245, -0.17967832),
                Quat::new(0.6710977, -0.117458284, 0.69319147, -0.23519549),
            ],
        );
        let needles = sweep(
            [
                v(3.9960132, 3.999179, 0.013910785),
                v(-7.05271, 3.9305518, 12.491842),
            ],
            [
                Quat::new(0.42252237, -0.6838259, -0.5219745, -0.28530613),
                Quat::new(0.5789467, -0.6467628, -0.40937158, -0.2809513),
            ],
        );
        for (hull, sweep, side) in [(&plate, plates, -4.005), (&needle, needles, 4.005)] {
            let (wall, hull) = (Cloud::hull(&wall), Cloud::hull(hull));
            let still = Sweep::still(&at(0.0, 0.0, side));
            let hit = time_of_impact(&wall, &still, &hull, &sweep, 1.0).expect("it goes through");
            let place = Place::from(&still.at(0.0)).seen(&Path::from(&sweep).at(hit.part.into()));
            let gap = cores(&wall, &hull, &place, &mut Ends::default(), f64::INFINITY).gap;
            assert!(
                (gap - f64::from(SLOP)).abs() < 0.3 * f64::from(SLOP),
                "{gap}"
            );
            // On the side it came from.
            assert!(sweep.centre(hit.part).z.abs() < 4.0, "{hit:?}");
        }
    }

    /// A closed room of 8 by 8 by 8 metres with walls of 1 cm, and everything in it at 1,000 m/s, again
    /// and again, with nobody who solves contacts and turns it back: plates, needles, crumbs, balls, coins.
    #[test]
    fn nothing_leaves_a_closed_room() {
        let mut scene = Scene::new();
        for side in [-4.005, 4.005] {
            scene.add(
                Kind::Static,
                cube(Vec3::new(0.005, 4.01, 4.01)),
                at(side, 0.0, 0.0),
            );
            scene.add(
                Kind::Static,
                cube(Vec3::new(4.01, 0.005, 4.01)),
                at(0.0, side, 0.0),
            );
            scene.add(
                Kind::Static,
                cube(Vec3::new(4.01, 4.01, 0.005)),
                at(0.0, 0.0, side),
            );
        }
        stays_inside(scene, 400, &mut Dice::new(4));
    }

    /// The same between triangles, which have no thickness at all, and with hills as the floor.
    #[test]
    fn nothing_leaves_a_room_of_triangles() {
        let corners: Vec<_> = (0..8)
            .map(|i| Vec3::new((i & 1) as f32, (i >> 1 & 1) as f32, (i >> 2) as f32) * 8.0)
            .map(|p| p - Vec3::splat(4.0))
            .collect();
        // Seen from inside, against the clock.
        let sides = [
            [0, 2, 6, 4],
            [1, 5, 7, 3],
            [0, 4, 5, 1],
            [2, 3, 7, 6],
            [0, 1, 3, 2],
            [4, 6, 7, 5],
        ];
        let triangles: Vec<_> = (sides.iter())
            .flat_map(|&[a, b, c, d]| [[a, b, c], [a, c, d]])
            .collect();
        let mesh = |triangles: &[[u32; 3]]| Shape::Mesh {
            mesh: Mesh::new(&corners, triangles).expect("a room").into(),
            scale: Vec3::splat(1.0),
        };
        let middle = corners[0] + corners[2] + corners[6] + corners[4];
        let up = (corners[2] - corners[0]).cross(corners[6] - corners[0]);
        assert!(up.dot(middle) < 0.0, "the front is inside");
        let mut scene = Scene::new();
        scene.add(Kind::Static, mesh(&triangles), Pose::IDENTITY);
        stays_inside(scene, 200, &mut Dice::new(5));

        let mut scene = Scene::new();
        scene.add(Kind::Static, mesh(&triangles), Pose::IDENTITY);
        let hills: Vec<_> = (0..81).map(|i| (i * i % 7) as f32 / 7.0).collect();
        let hills = Height::new(&hills, 9, Vec3::new(8.0, 1.0, 8.0)).expect("hills");
        scene.add(
            Kind::Static,
            Shape::Height(hills.into()),
            at(0.0, -3.9, 0.0),
        );
        stays_inside(scene, 200, &mut Dice::new(6));
    }

    /// Throws `count` things about in a room of 8 metres around zero.
    fn stays_inside(mut scene: Scene, count: usize, dice: &mut Dice) {
        let walls = scene.bodies.len();
        for i in 0..count {
            let shape = match i % 10 {
                0 => cube(Vec3::new(1.0, 0.005, 1.0)),
                1 => cube(Vec3::new(0.005, 1.5, 0.005)),
                2 => cube(Vec3::splat(0.01)),
                3 => cube(Vec3::splat(0.5)),
                4 => Shape::Sphere(crate::shape::Sphere {
                    centre: dice.vec(0.2),
                    radius: dice.range(0.01, 0.3),
                }),
                5 => Shape::Capsule(crate::shape::Capsule {
                    a: dice.vec(0.5),
                    b: dice.vec(0.5),
                    radius: 0.02,
                }),
                6 => cube(Vec3::new(1.0, 0.3, 0.002)),
                7 => disc(0.012, 0.001),
                8 => disc(0.4, 0.004),
                _ => cube(Vec3::new(0.3, 0.3, 0.003)),
            };
            let pose = Pose::new(dice.vec(2.0), turn(dice));
            scene.add(Kind::Dynamic, shape, pose);
        }
        let fast: Vec<u32> = (walls as u32..scene.bodies.len() as u32).collect();
        let pools = [Pool::one(), Pool::new(6)];
        let mut stopped = 0;
        for step in 0..60 {
            for i in walls..scene.bodies.len() {
                let way = dice.vec(1.0).try_normalize(1e-6).unwrap_or(Vec3::X);
                let spin = if step % 2 == 0 {
                    Vec3::ZERO
                } else {
                    dice.vec(0.45)
                };
                scene.fly(i, way * (1000.0 / 60.0), spin);
            }
            let before = scene.bodies.clone();
            let stops = scene.stop(&pools[0], &fast);
            let one = std::mem::replace(&mut scene.bodies, before);
            assert_eq!(stops, scene.stop(&pools[1], &fast));
            assert_eq!(one, scene.bodies, "the same with six threads");
            stopped += stops.len();
            for body in &scene.bodies[walls..] {
                let middle = body.pose.point(middle_of(
                    &scene.colliders[body.colliders[0] as usize].shape,
                ));
                let far = middle.x.abs().max(middle.y.abs()).max(middle.z.abs());
                assert!(far < 4.0, "step {step}: {middle:?} is outside");
            }
        }
        // 16 m in a room of 8 m always end at a wall.
        assert_eq!(stopped, 60 * fast.len());
    }

    /// What is long comes to a thin wall end first and must not be seen on the other side, not even for
    /// a moment, though its middle stays far in front. In thick ground what hangs on joints may sink for
    /// contacts to push it out, as stopping it there would tear at them.
    #[test]
    fn nothing_long_pokes_through_a_wall() {
        let mut dice = Dice::new(17);
        for long in [
            Vec3::new(1.5, 0.02, 0.02),
            Vec3::new(0.4, 0.006, 0.006),
            Vec3::new(1.0, 0.45, 0.02),
        ] {
            let slim = long.y.min(long.z);
            for speed in [5.0, 20.0, 40.0, 100.0, 1000.0] {
                for _ in 0..40 {
                    let mut scene = Scene::new();
                    let wall = cube(Vec3::new(0.005, 9.0, 9.0));
                    scene.add(Kind::Static, wall, at(0.005, 0.0, 0.0));
                    let way = speed / 60.0;
                    let turn = Quat::new(1.0, 0.0, 0.0, dice.range(-0.05, 0.05)).normalize();
                    let front = |pose: &Pose| {
                        let ends = (0..8).map(|k| {
                            let side = |bit: i32| if k >> bit & 1 == 1 { 1.0 } else { -1.0 };
                            let corner = long * Vec3::new(side(0), side(1), side(2));
                            pose.point(corner).x
                        });
                        ends.fold(f32::MIN, f32::max)
                    };
                    let mut pose = Pose::new(Vec3::ZERO, turn);
                    // Its foremost corner begins a little before the wall.
                    pose.at.x = -front(&pose) - 0.02 - dice.range(0.0, 0.9) * way;
                    let i = scene.add(Kind::Dynamic, cube(long), pose);
                    scene.fly(i, Vec3::X * way, Vec3::ZERO);
                    scene.stop(&Pool::one(), &[i as u32]);
                    let end = front(&scene.bodies[i].pose);
                    assert!(
                        end < slim.max(0.01) + SLOP,
                        "{long:?} at {speed} m/s: {end}"
                    );
                }
            }
        }
        let mut scene = Scene::new();
        let ground = cube(Vec3::new(9.0, 0.5, 9.0));
        scene.add(Kind::Static, ground, at(0.0, -0.5, 0.0));
        let shin = Shape::Capsule(crate::shape::Capsule {
            a: Vec3::Y * -0.14,
            b: Vec3::Y * 0.14,
            radius: 0.065,
        });
        let i = scene.add(Kind::Dynamic, shin, at(0.0, 0.21, 0.0));
        scene.fly(i, Vec3::Y * -0.1, Vec3::ZERO);
        scene.bodies[i].joints.push(0);
        assert_eq!(scene.stop(&Pool::one(), &[i as u32]), []);
        // Without a joint nothing tears, and then it stays on top.
        scene.bodies[i].joints.clear();
        assert_eq!(scene.stop(&Pool::one(), &[i as u32]).len(), 1);
    }

    /// A chain that lies on the ground and is pushed into it everywhere. All of it is lifted, once, by what
    /// the deepest link needs, and that takes as long as there are links and not as their number times
    /// itself.
    #[test]
    fn a_long_chain_on_the_ground_is_lifted_as_one() {
        let lift = |links: usize| {
            let mut scene = Scene::new();
            let ground = cube(Vec3::new(links as f32, 0.5, 9.0));
            scene.add(Kind::Static, ground, at(0.0, -0.5, 0.0));
            let mut falls = Vec::new();
            for i in 0..links {
                let x = i as f32 - 0.5 * links as f32;
                let link = cube(Vec3::new(0.45, 0.05, 0.05));
                let body = scene.add(Kind::Dynamic, link, at(x, 0.055, 0.0));
                // Each deeper than the one before, so that each has something to lift.
                falls.push(0.2 + 0.1 * i as f32 / links as f32);
                scene.fly(body, Vec3::Y * -falls[i], Vec3::ZERO);
                scene.contacts.push(Contact {
                    flags: contact::flag::TOUCHING,
                    ..crate::refresh::tests::contact([0, body as u32])
                });
                scene.bodies[body].contacts.push(i as u32);
                if i > 0 {
                    let pair = [body as u32 - 1, body as u32];
                    let frames = [at(0.5, 0.0, 0.0), at(-0.5, 0.0, 0.0)];
                    let kind = crate::joint::JointKind::Ball(Default::default());
                    let joint = Joint::new(pair, frames, kind).expect("a joint");
                    for body in pair {
                        (scene.bodies[body as usize].joints).push(scene.joints.len() as u32);
                    }
                    scene.joints.push(joint);
                }
            }
            let fast: Vec<u32> = (1..=links as u32).collect();
            let begun = std::time::Instant::now();
            assert_eq!(scene.stop(&Pool::one(), &fast).len(), links);
            let took = begun.elapsed();
            let deepest = falls.iter().copied().fold(0.0, f32::max);
            for (body, fall) in scene.bodies[1..].iter().zip(&falls) {
                // None is at an earlier moment than the others, and the deepest is held at its middle.
                let y = body.pose.at.y + fall - deepest;
                assert!((0.0..0.055).contains(&y), "{y} of {links}");
                assert!((body.pose.at.y - body.centre.y).abs() < 1e-5);
                assert_eq!(body.flags & flag::STOPPED, 0);
            }
            took
        };
        // The least of several, as other programs can only make it longer.
        let least = |links| (0..3).map(|_| lift(links)).min().expect("three");
        let (short, long) = (least(250), least(2000));
        println!("{short:?} for 250 links, {long:?} for 2,000");
        assert!(long < 24 * short, "{long:?} against {short:?}");
    }

    /// What slides over the ground is not held up by it, also when gravity pressed it in a little or it
    /// is a hair above, but the kerb at the end stops it.
    #[test]
    fn sliding_goes_on() {
        for up in [-0.004, 0.0, 0.004, 0.0062, 0.02] {
            for fall in [0.0, 0.003, 0.05] {
                let mut scene = Scene::new();
                scene.add(
                    Kind::Static,
                    cube(Vec3::new(50.0, 0.5, 50.0)),
                    at(0.0, -0.5, 0.0),
                );
                let i = scene.add(
                    Kind::Dynamic,
                    cube(Vec3::splat(0.25)),
                    at(0.0, 0.25 + up, 0.0),
                );
                scene.fly(i, Vec3::new(5.0, -fall, 0.0), Vec3::ZERO);
                assert_eq!(scene.stop(&Pool::one(), &[i as u32]), [], "{up} {fall}");
                scene.add(
                    Kind::Static,
                    cube(Vec3::new(0.01, 0.1, 5.0)),
                    at(3.0, 0.1, 0.0),
                );
                let stops = scene.stop(&Pool::one(), &[i as u32]);
                assert_eq!(stops.len(), 1, "{up} {fall}");
                assert!((stops[0].part - 2.735 / 5.0).abs() < 1e-3, "{:?}", stops[0]);
                assert!(stops[0].normal.approx_eq(-Vec3::X, 1e-4), "{:?}", stops[0]);
                assert_ne!(scene.bodies[i].flags & flag::STOPPED, 0);
            }
        }
    }

    /// Only bullets are held against what moves.
    #[test]
    fn bullets_meet_what_moves() {
        for bullet in [false, true] {
            let mut scene = Scene::new();
            scene.add(
                Kind::Dynamic,
                cube(Vec3::new(0.02, 1.0, 1.0)),
                at(3.0, 0.0, 0.0),
            );
            let ball = Shape::Sphere(crate::shape::Sphere {
                centre: Vec3::ZERO,
                radius: 0.01,
            });
            let i = scene.add(Kind::Dynamic, ball, at(0.0, 0.0, 0.0));
            scene.bodies[i].flags |= if bullet { flag::BULLET } else { 0 };
            scene.fly(i, Vec3::X * 13.0, Vec3::ZERO);
            let stops = scene.stop(&Pool::one(), &[i as u32]);
            assert_eq!(stops.len(), usize::from(bullet));
            let x = scene.bodies[i].centre.x;
            assert!((x - if bullet { 2.97 } else { 13.0 }).abs() < 2e-3, "{x}");
        }
    }
}
