//! Contacts solved one at a time. This serves the overflow of the constraint graph and measures the
//! wide solver in tests, so it is written to be read. Follows Box3D's `contact_solver.c` (MIT, ©
//! Erin Catto).
//!
//! How far two bodies are apart at a point is followed through the substeps without looking at their
//! shapes again. With the normal held, `gap = gap₀ + n · (moved_b − moved_a + turned_b b − turned_a a
//! − (b − a))`, where `a` and `b` point from the centres to where they touch.

use super::sym::{SMALLEST, Sym};
use super::{Bodies, LEAST_WEIGHT, STOPPED_FROM, STOPPED_GAP, Weight};
use crate::NONE;
use crate::axle::across;
use crate::body::{State, flag};
use crate::contact::Contact;
use crate::manifold::Pushes;
use crate::math::{Vec3, square};
use crate::step::{Soft, Step};
use crate::tuning::{BOUNCE_SPEED, POINTS, SPECULATIVE};

#[derive(Debug, Clone, Copy, Default)]
struct Point {
    a: Vec3,
    b: Vec3,
    /// The two as they were when the step began.
    arms: [Vec3; 2],
    /// The gap less what the two arms make of it now.
    base: f32,
    push: f32,
    total: f32,
    /// Part of `total` that made it bounce.
    bounced: f32,
    /// What the two weigh against a push here.
    mass: f32,
    /// How far it is from the middle.
    lever: f32,
    speed: f32,
}

#[derive(Debug, Clone, Copy, Default)]
struct Touch {
    normal: Vec3,
    along: [Vec3; 2],
    points: [Point; POINTS],
    count: usize,
    /// Where friction holds, from both centres.
    middle: [Vec3; 2],
    /// The same when the step began.
    begun: [Vec3; 2],
    /// Inverse of what the two weigh against friction: `xx`, `xy`, `yy`.
    friction_mass: [f32; 3],
    friction: [f32; 2],
    belt: [f32; 2],
    twist_mass: f32,
    twist: f32,
    rolling: Vec3,
}

#[derive(Debug, Clone, Copy)]
struct Pair {
    /// Of what is round, where its axle was when the step began: then its arms do not turn about that.
    axles: [Option<Vec3>; 2],
    dt: f32,
    contact: u32,
    /// Places of the states, or [`NONE`].
    states: [u32; 2],
    masses: [f32; 2],
    inertias: [Sym; 2],
    soft: Soft,
    rolling_mass: Sym,
    friction: f32,
    bounce: f32,
    rolling: f32,
    first: usize,
    count: usize,
}

/// The contacts of one colour while they are solved.
#[derive(Debug, Clone, Default)]
pub struct Plain {
    pairs: Vec<Pair>,
    touches: Vec<Touch>,
}

/// Two bodies while a contact pushes them.
struct Both {
    a: State,
    b: State,
}

impl Both {
    fn read(pair: &Pair, states: &[State]) -> Self {
        let one = |i: u32| {
            if i == NONE {
                State::STILL
            } else {
                states[i as usize]
            }
        };
        Self {
            a: one(pair.states[0]),
            b: one(pair.states[1]),
        }
    }

    fn write(&self, pair: &Pair, states: &mut [State]) {
        for (i, from) in pair.states.into_iter().zip([&self.a, &self.b]) {
            // What cannot be pushed may be touched by others at the same time.
            if from.flags & flag::DYNAMIC != 0 {
                let to = &mut states[i as usize];
                to.velocity = from.velocity;
                to.spin = from.spin;
            }
        }
    }

    /// How fast the second runs from the first where they touch.
    fn speed(&self, a: Vec3, b: Vec3) -> Vec3 {
        self.b.velocity + self.b.spin.cross(b) - self.a.velocity - self.a.spin.cross(a)
    }

    fn push(&mut self, pair: &Pair, a: Vec3, b: Vec3, push: Vec3) {
        self.a.velocity -= push * pair.masses[0];
        self.b.velocity += push * pair.masses[1];
        self.turn(pair, a.cross(push), b.cross(push));
    }

    fn turn(&mut self, pair: &Pair, a: Vec3, b: Vec3) {
        self.a.spin -= pair.inertias[0].times(a);
        self.b.spin += pair.inertias[1].times(b);
    }

    /// Gives them `times` what the contact pushes.
    fn warm(&mut self, pair: &Pair, t: &Touch, times: f32) {
        let friction = t.along[0] * t.friction[0] + t.along[1] * t.friction[1];
        self.push(pair, t.middle[0], t.middle[1], friction * times);
        for p in &t.points[..t.count] {
            self.push(pair, p.a, p.b, t.normal * (p.push * times));
        }
        let twist = (t.normal * t.twist + t.rolling) * times;
        self.turn(pair, twist, twist);
    }

    /// Where the two bodies have taken the ends of these arms, from where each centre was.
    fn went(&self, pair: &Pair, arms: [Vec3; 2]) -> [Vec3; 2] {
        let went = |i: usize, state: &State, arm: Vec3| {
            let turned = match pair.axles[i] {
                None => state.turn().rotate_vec(arm) - arm,
                Some(axle) => (state.turn().rotate_vec(axle) - axle) * axle.dot(arm),
            };
            state.moved + turned
        };
        [went(0, &self.a, arms[0]), went(1, &self.b, arms[1])]
    }

    fn gap(&self, pair: &Pair, normal: Vec3, point: &Point) -> f32 {
        let [a, b] = self.went(pair, point.arms);
        let apart = b - a;
        apart.dot(normal) + point.base
    }
}

fn one_over(v: f32) -> f32 {
    if v > 0.0 { 1.0 / v } else { 0.0 }
}

impl Plain {
    /// Reads the contacts `which`. Says whether one of them may bounce.
    pub fn prepare(
        &mut self,
        which: impl Iterator<Item = u32>,
        contacts: &[Contact],
        bodies: &Bodies,
        step: &Step,
    ) -> bool {
        self.pairs.clear();
        self.touches.clear();
        let mut bounces = false;
        for index in which {
            let contact = &contacts[index as usize];
            let first = self.touches.len();
            let states = contact.bodies.map(|b| bodies.place(b));
            let weights = states.map(|s| bodies.weight(s));
            let masses = weights.map(|w| w.inverse_mass);
            let inertias = weights.map(|w| w.inverse_inertia);
            let axles = [0, 1].map(|i| {
                let round = weights[i].flags & flag::ROUND != 0;
                round.then(|| bodies.tumbles[states[i] as usize].axle)
            });
            let mut pair = Pair {
                axles,
                dt: step.dt,
                contact: index,
                states,
                masses,
                inertias,
                soft: if masses[0] == 0.0 || masses[1] == 0.0 {
                    step.fixed
                } else {
                    step.contact
                },
                rolling_mass: Sym::default(),
                friction: contact.friction,
                bounce: contact.bounce,
                rolling: contact.rolling,
                first,
                count: contact.manifolds().len(),
            };
            bounces |= contact.bounce > 0.0;
            if contact.rolling > 0.0 {
                pair.rolling_mass = inertias[0].plus(&inertias[1]).inverse();
            }
            // What was stopped on its way in stands a hair off, so that it is not thrown back.
            let stopped = (weights[0].flags | weights[1].flags) & flag::STOPPED != 0;
            let both = Both::read(&pair, bodies.states);
            for manifold in contact.manifolds() {
                self.touches
                    .push(touch(manifold, contact.belt, &pair, &both, stopped));
            }
            self.pairs.push(pair);
        }
        bounces
    }

    /// Pushes with what the last substep needed, which is close to what this one needs.
    pub fn warm(&self, states: &mut [State]) {
        for pair in &self.pairs {
            let mut both = Both::read(pair, states);
            for t in &self.touches[pair.first..pair.first + pair.count] {
                both.warm(pair, t, 1.0);
            }
            both.write(pair, states);
        }
    }

    /// Drives what overlaps apart, and keeps what does not from meeting within the substep.
    pub fn push(&mut self, states: &mut [State], step: &Step) {
        for pair in &self.pairs {
            let mut both = Both::read(pair, states);
            let soft = pair.soft;
            for t in &mut self.touches[pair.first..pair.first + pair.count] {
                for p in &mut t.points[..t.count] {
                    let gap = both.gap(pair, t.normal, p);
                    let (bias, mass, lets_go) = if gap > 0.0 {
                        (gap * step.per_h, 1.0, 0.0)
                    } else {
                        let bias = (soft.mass * soft.bias * gap).max(-step.part_speed);
                        (bias, soft.mass, soft.impulse)
                    };
                    let speed = both.speed(p.a, p.b).dot(t.normal);
                    let more = -p.mass * (mass * speed + bias) - lets_go * p.push;
                    let push = (p.push + more).max(0.0);
                    both.push(pair, p.a, p.b, t.normal * (push - p.push));
                    p.push = push;
                }
            }
            both.write(pair, states);
        }
    }

    /// Takes away again the speed that came from pushing apart, and rubs.
    pub fn hold(&mut self, states: &mut [State], weights: &[Weight], step: &Step) {
        for pair in &mut self.pairs {
            let mut both = Both::read(pair, states);
            if (both.a.flags | both.b.flags) & flag::TURNS != 0 {
                let (a, b) = (both.a, both.b);
                let far = [a, b].map(|state| state.flags & flag::TURNS != 0);
                let faster = b.spin.length_sq() <= a.spin.length_sq();
                let with = usize::from(!(far[0] && (faster || !far[1])));
                let afresh = (a.flags | b.flags) & flag::AFRESH != 0;
                for t in &mut self.touches[pair.first..pair.first + pair.count] {
                    both.warm(pair, t, -1.0);
                }
                let weights = pair.states.map(|s| weights.get(s as usize));
                pair.inertias = weights.map(|w| w.map_or(Sym::default(), |w| w.inverse_inertia));
                pair.rolling_mass = if pair.rolling > 0.0 {
                    pair.inertias[0].plus(&pair.inertias[1]).inverse()
                } else {
                    Sym::default()
                };
                for t in &mut self.touches[pair.first..pair.first + pair.count] {
                    if afresh {
                        t.forget();
                    }
                    renew(t, pair, &both, with);
                    // What it has pushed is as if with the new arms, see `renew` in [`super::wide`].
                    both.warm(pair, t, 1.0);
                }
                // Who turned far has already lost what this gave, see `moves::renew`.
                for (now, then) in [(&mut both.a, a), (&mut both.b, b)] {
                    if then.flags & flag::AFRESH != 0 {
                        *now = then;
                    }
                }
            }
            for t in &mut self.touches[pair.first..pair.first + pair.count] {
                let (mut pushed, mut levers) = (0.0, 0.0);
                for p in &mut t.points[..t.count] {
                    let bias = (both.gap(pair, t.normal, p) * step.per_h).max(0.0);
                    let speed = both.speed(p.a, p.b).dot(t.normal);
                    let push = (p.push - p.mass * (speed + bias)).max(0.0);
                    both.push(pair, p.a, p.b, t.normal * (push - p.push));
                    p.push = push;
                    p.total += push;
                    pushed += push;
                    levers += p.lever * push;
                }
                if pair.rolling > 0.0 {
                    let speed = both.b.spin - both.a.spin;
                    let wanted = t.rolling - pair.rolling_mass.times(speed);
                    let rolling = shorter(wanted, pair.rolling * pushed);
                    let more = rolling - t.rolling;
                    both.turn(pair, more, more);
                    t.rolling = rolling;
                }
                {
                    let most = pair.friction * levers;
                    let speed = t.normal.dot(both.b.spin - both.a.spin);
                    let twist = (t.twist - t.twist_mass * speed).min(most).max(-most);
                    let more = t.normal * (twist - t.twist);
                    both.turn(pair, more, more);
                    t.twist = twist;
                }
                // Friction comes last, which keeps stacks steadier.
                let [a, b] = t.middle;
                let slip = both.speed(a, b);
                let slip = [0, 1].map(|i| slip.dot(t.along[i]) - t.belt[i]);
                let [xx, xy, yy] = t.friction_mass;
                let wanted = Vec3::new(
                    t.friction[0] - (xx * slip[0] + xy * slip[1]),
                    t.friction[1] - (xy * slip[0] + yy * slip[1]),
                    0.0,
                );
                let friction = shorter(wanted, pair.friction * pushed);
                let more = t.along[0] * (friction.x - t.friction[0])
                    + t.along[1] * (friction.y - t.friction[1]);
                both.push(pair, a, b, more);
                t.friction = [friction.x, friction.y];
            }
            both.write(pair, states);
        }
    }

    /// Lets what came in fast fly off again. A point gets back at most the bounce's part of what it
    /// took to stop it, so nothing ever flies higher than it fell.
    pub fn bounce(&mut self, states: &mut [State], step: &Step) {
        for pair in self.pairs.iter().filter(|p| p.bounce > 0.0) {
            let mut both = Both::read(pair, states);
            for t in &mut self.touches[pair.first..pair.first + pair.count] {
                for p in &mut t.points[..t.count] {
                    let stopping = p.total - p.bounced;
                    let flies = p.speed < -BOUNCE_SPEED && stopping > 0.0;
                    let bias = if flies {
                        pair.bounce * p.speed
                    } else {
                        (both.gap(pair, t.normal, p) * step.per_h).max(0.0)
                    };
                    let speed = both.speed(p.a, p.b).dot(t.normal);
                    let mut more = (p.push - p.mass * (speed + bias)).max(0.0) - p.push;
                    // Of that, what still stops it.
                    let stops = (-p.mass * speed).max(0.0).min(more.max(0.0));
                    if flies {
                        let most = pair.bounce * (stopping + stops) - p.bounced;
                        more = more.min(stops + most.max(0.0));
                    }
                    p.push += more;
                    p.bounced += more - stops;
                    p.total += more;
                    both.push(pair, p.a, p.b, t.normal * more);
                }
            }
            both.write(pair, states);
        }
    }

    /// Writes into the contacts what the next step begins with.
    pub fn store(&self, contacts: &mut [Contact]) {
        for pair in &self.pairs {
            let manifolds = contacts[pair.contact as usize].manifolds_mut();
            for (m, t) in manifolds.iter_mut().zip(&self.touches[pair.first..]) {
                let real = &t.points[..t.count];
                m.pushes = Pushes {
                    friction: t.along[0] * t.friction[0] + t.along[1] * t.friction[1],
                    twist: t.twist,
                    rolling: t.rolling,
                    met: real.iter().fold(0.0, |met, p| met.max(-p.speed)),
                    ..Pushes::default()
                };
                for (i, p) in real.iter().enumerate() {
                    (m.pushes.last[i], m.pushes.total[i]) = (p.push, p.total);
                }
            }
        }
    }
}

/// `v`, but no longer than `most`.
fn shorter(v: Vec3, most: f32) -> Vec3 {
    let sq = v.length_sq();
    if sq > most * most {
        v * (most / sq.sqrt())
    } else {
        v
    }
}

/// How far a contact with something round is from where it is now when half of the step is over, see
/// `axles` in [`super::wide`].
fn halfway(pair: &Pair, both: &Both, arms: [Vec3; 2]) -> Vec3 {
    let mut far = Vec3::ZERO;
    for (i, state) in [&both.a, &both.b].into_iter().enumerate() {
        if let Some(axle) = pair.axles[i]
            && pair.masses[1 - i] == 0.0
        {
            let there = axle + state.spin.cross(axle) * (0.5 * pair.dt);
            let there = there * one_over(there.length());
            far += (there - axle) * axle.dot(arms[i]);
        }
    }
    far
}

fn touch(
    m: &crate::manifold::Manifold,
    belt: Vec3,
    pair: &Pair,
    both: &Both,
    stopped: bool,
) -> Touch {
    let normal = m.normal;
    let (first, second) = square(normal);
    let mut t = Touch {
        normal,
        along: [first, second],
        count: m.count as usize,
        friction: [m.pushes.friction.dot(first), m.pushes.friction.dot(second)],
        belt: [belt.dot(first), belt.dot(second)],
        twist: m.pushes.twist,
        rolling: if pair.rolling > 0.0 {
            m.pushes.rolling
        } else {
            Vec3::ZERO
        },
        ..Touch::default()
    };
    let mut weights = 0.0;
    for (i, (p, from)) in t.points.iter_mut().zip(m.points()).enumerate() {
        let (a, b) = (from.a, m.from_second(i));
        let mut gap = from.gap;
        if stopped && gap > STOPPED_FROM {
            gap = gap.max(STOPPED_GAP);
        }
        *p = Point {
            a,
            b,
            arms: [a, b],
            base: gap,
            push: m.pushes.last[i],
            ..Point::default()
        };
        // Points that are about to touch count too, the less the farther they are, so that the
        // middle glides instead of jumping when one begins to.
        let weight = (2.0 - gap / SPECULATIVE).clamp(LEAST_WEIGHT, 1.0);
        t.middle[0] += a * weight;
        t.middle[1] += b * weight;
        weights += weight;
    }
    t.middle = t.middle.map(|m| m * one_over(weights));
    t.begun = t.middle;
    let halfway = halfway(pair, both, t.middle);
    t.middle = t.middle.map(|m| m + halfway);
    for p in &mut t.points[..t.count] {
        (p.a, p.b) = (p.a + halfway, p.b + halfway);
        p.speed = both.speed(p.a, p.b).dot(normal);
    }
    weigh(&mut t, pair);
    t
}

impl Touch {
    /// Pushes nothing any more.
    fn forget(&mut self) {
        for p in &mut self.points {
            p.push = 0.0;
        }
        (self.friction, self.twist, self.rolling) = ([0.0; 2], 0.0, Vec3::ZERO);
    }
}

/// Moves the points to where the first or second body has taken them, see `renew` in [`super::wide`].
fn renew(t: &mut Touch, pair: &Pair, both: &Both, with: usize) {
    let went = |arms: [Vec3; 2]| {
        let by = both.went(pair, arms)[with];
        [arms[0] + by - both.a.moved, arms[1] + by - both.b.moved]
    };
    t.middle = went(t.begun);
    for p in &mut t.points[..t.count] {
        [p.a, p.b] = went(p.arms);
    }
    weigh(t, pair);
}

/// Works out how the two bodies answer to pushes at the points and to friction.
fn weigh(t: &mut Touch, pair: &Pair) {
    let (normal, [first, second]) = (t.normal, t.along);
    let masses = pair.masses[0] + pair.masses[1];
    let heavy = |a: Vec3, b: Vec3, c: Vec3, d: Vec3| {
        // How much a turning push `a`, `b` on the two bodies speeds up the turn `c`, `d`.
        c.dot(pair.inertias[0].times(a)) + d.dot(pair.inertias[1].times(b))
    };
    for p in &mut t.points[..t.count] {
        let (a, b) = (p.a.cross(normal), p.b.cross(normal));
        p.mass = one_over(masses + heavy(a, b, a, b));
    }
    for p in &mut t.points[..t.count] {
        p.lever = across(p.a - t.middle[0], normal).length();
    }
    let [(a, c), (b, d)] = t.middle.map(|m| (m.cross(first), m.cross(second)));
    let xx = masses + heavy(a, b, a, b);
    let xy = heavy(a, b, c, d);
    let yy = masses + heavy(c, d, c, d);
    let det = xx * yy - xy * xy;
    t.friction_mass = if det.abs() > SMALLEST {
        [yy / det, -xy / det, xx / det]
    } else {
        [0.0; 3]
    };
    t.twist_mass = one_over(heavy(normal, normal, normal, normal));
}
