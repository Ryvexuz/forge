//! Contacts solved one at a time. This serves the overflow of the constraint graph and measures the
//! wide solver in tests, so it is written to be read. Follows Box3D's `contact_solver.c` (MIT, ©
//! Erin Catto).
//!
//! How far two bodies are apart at a point is followed through the substeps without looking at their
//! shapes again. With the normal held, `gap = gap₀ + n · (moved_b − moved_a + turned_b b − turned_a a
//! − (b − a))`, where `a` and `b` point from the centres to where they touch.

use super::sym::Sym;
use super::{
    ALIKE, Bodies, HARD_LANDING, LEAST_TURNED, LEAST_WEIGHT, STOPPED_FROM, STOPPED_GAP, Weight,
};
use crate::NONE;
use crate::axle::across;
use crate::body::{State, flag};
use crate::contact::{Contact, flag as contact_flag};
use crate::manifold::Pushes;
use crate::math::{Vec3, square};
use crate::step::{Soft, Step};
use crate::tuning::{BOUNCE_SPEED, PASSES, POINTS, SPECULATIVE};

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
    /// See `Touch::alike` and `Touch::hard` in [`super::wide`].
    alike: f32,
    hard: bool,
}

#[derive(Debug, Clone, Copy)]
struct Pair {
    /// Of what is round, where its axle was when the step began: then its arms do not turn about that.
    axles: [Option<Vec3>; 2],
    /// How much of an arm stays upright however they turn, see [`super::many::Tumble::core`]: along the normal, so it is
    /// less than zero for the second.
    cores: [f32; 2],
    dt: f32,
    contact: u32,
    /// Places of the states, or [`NONE`].
    states: [u32; 2],
    masses: [f32; 2],
    inertias: [Sym; 2],
    soft: Soft,
    rolling_mass: Sym,
    /// See [`contact_flag::AHEAD`].
    ahead: bool,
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
    fn went(&self, pair: &Pair, normal: Vec3, arms: [Vec3; 2]) -> [Vec3; 2] {
        let went = |i: usize, state: &State, arm: Vec3| {
            let arm = arm - normal * pair.cores[i];
            let turned = match pair.axles[i] {
                None => state.turn().rotate_vec(arm) - arm,
                Some(axle) => swung(axle, state.turn().rotate_vec(axle) - axle, arm),
            };
            state.moved + turned
        };
        [went(0, &self.a, arms[0]), went(1, &self.b, arms[1])]
    }

    fn gap(&self, pair: &Pair, normal: Vec3, point: &Point) -> f32 {
        let [a, b] = self.went(pair, normal, point.arms);
        let apart = b - a;
        apart.dot(normal) + point.base
    }
}

/// How an arm changes with an axle that changes by `by`: it takes the shortest turn there. So where a
/// barrel touches stays below it as it rolls, but goes down with the rim that it leans over. Nothing
/// changes for a ball, whose axle is zero.
pub(super) fn swung(axle: Vec3, by: Vec3, arm: Vec3) -> Vec3 {
    let (along, more) = (axle.dot(arm), 0.5 * by.dot(arm));
    let sq = by.length_sq();
    let bent = (along + more) * (sq / (4.0 - sq).max(LEAST_TURNED));
    by * (along - more) - axle * (2.0 * more) - (axle * 2.0 + by) * bent
}

/// How an arm changes with a turn by so much, which is little. No turn changes nothing to the last bit.
fn turned_by(by: Vec3, arm: Vec3) -> Vec3 {
    let aside = by.cross(arm);
    let more = aside.length_sq() * one_over(arm.length_sq());
    let long = (1.0 + more).sqrt();
    (aside - arm * (more / (1.0 + long))) * (1.0 / long)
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
            let core = |i: usize| match weights[i].flags & (flag::ROUND | flag::ON_BALLS) {
                0 => 0.0,
                _ => bodies.tumbles[states[i] as usize].core,
            };
            let mut pair = Pair {
                axles,
                cores: [core(0), -core(1)],
                dt: step.dt,
                contact: index,
                states,
                masses,
                inertias,
                soft: if (weights[0].flags | weights[1].flags) & flag::SMALL != 0 {
                    step.small
                } else if masses[0] == 0.0 || masses[1] == 0.0 {
                    step.fixed
                } else {
                    step.contact
                },
                rolling_mass: Sym::default(),
                ahead: contact.flags & contact_flag::AHEAD != 0,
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
                let mut limits = [[0.0f32; POINTS]; 2];
                for (i, p) in t.points[..t.count].iter().enumerate() {
                    let gap = both.gap(pair, t.normal, p);
                    let (bias, mass, lets_go) = if gap > 0.0 {
                        (gap * step.per_h, 1.0, 0.0)
                    } else {
                        let bias = (soft.mass * soft.bias * gap).max(-step.part_speed);
                        (bias, soft.mass, soft.impulse)
                    };
                    limits[0][i] = p.push - (p.mass * bias + lets_go * p.push);
                    limits[1][i] = p.mass * mass;
                }
                push_points_plain(pair, &mut both, t, &limits);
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
                let states_ab = [a, b];
                pair.inertias = std::array::from_fn(|side| {
                    let inv = weights
                        .get(pair.states[side] as usize)
                        .map_or(Sym::default(), |w| w.inverse_inertia);
                    let f = states_ab[side].flags;
                    if f & flag::TURNS != 0 && f & (flag::AFRESH | 0b11_1000) == 0 {
                        Sym::of(&crate::math::outside(states_ab[side].turn(), &inv.whole()))
                    } else {
                        inv
                    }
                });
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
                let mut limits = [[0.0f32; POINTS]; 2];
                for (i, p) in t.points[..t.count].iter().enumerate() {
                    let bias = (both.gap(pair, t.normal, p) * step.per_h).max(0.0);
                    limits[0][i] = p.push - p.mass * bias;
                    limits[1][i] = p.mass;
                }
                push_points_plain(pair, &mut both, t, &limits);
                let (mut pushed, mut levers) = (0.0, 0.0);
                for p in &mut t.points[..t.count] {
                    p.total += p.push;
                    pushed += p.push;
                    levers += p.lever * p.push;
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
                bounce_points_plain(pair, &mut both, t, step);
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

/// Off-diagonal coupling `K[i, j]` for `i > j`, matching `wide::pairs`.
fn pair_couplings(pair: &Pair, t: &Touch) -> [f32; POINTS * (POINTS - 1) / 2] {
    let mut pairs = [0.0f32; POINTS * (POINTS - 1) / 2];
    let n = t.count;
    if n <= 1 {
        return pairs;
    }
    let mass = pair.masses[0] + pair.masses[1];
    let mut arm_a = [Vec3::ZERO; POINTS];
    let mut arm_b = [Vec3::ZERO; POINTS];
    let mut turn_a = [Vec3::ZERO; POINTS];
    let mut turn_b = [Vec3::ZERO; POINTS];
    for i in 0..n {
        arm_a[i] = t.points[i].a.cross(t.normal);
        arm_b[i] = t.points[i].b.cross(t.normal);
        turn_a[i] = pair.inertias[0].times(arm_a[i]);
        turn_b[i] = pair.inertias[1].times(arm_b[i]);
        for q in 0..i {
            pairs[i * (i - 1) / 2 + q] = mass + arm_a[i].dot(turn_a[q]) + arm_b[i].dot(turn_b[q]);
        }
    }
    pairs
}

/// Permutation-invariant sum of off-diagonal couplings `sum_{i != j} K[j, i]`, matching `wide::row_off`.
fn row_off_plain(pairs: &[f32; POINTS * (POINTS - 1) / 2], n: usize, j: usize) -> f32 {
    let mut terms = [0.0f32; POINTS];
    let mut m = 0;
    for i in 0..n {
        if i == j {
            continue;
        }
        let (hi, lo) = if j > i { (j, i) } else { (i, j) };
        terms[m] = pairs[hi * (hi - 1) / 2 + lo];
        m += 1;
    }
    match n {
        1 => 0.0,
        2 => terms[0],
        3 => terms[0] + terms[1],
        _ => {
            let (t0, t1, t2) = (terms[0], terms[1], terms[2]);
            let (s0, s1) = (t0.min(t1), t0.max(t1));
            let (s1, s2) = (s1.min(t2), s1.max(t2));
            let (s0, s1) = (s0.min(s1), s0.max(s1));
            (s0 + s2) + s1
        }
    }
}

/// Matches `wide::common_step`.
fn common_step_plain(
    c: &[f32; POINTS],
    cur: &[f32; POINTS],
    active: &[bool; POINTS],
    n: usize,
    alike: f32,
) -> f32 {
    let (mut c_min, mut c_max, mut min_cur) = (f32::MAX, -f32::MAX, f32::MAX);
    for j in 0..n {
        if active[j] {
            c_min = c_min.min(c[j]);
            c_max = c_max.max(c[j]);
            min_cur = min_cur.min(cur[j]);
        }
    }
    let step = c_min.max(0.0) + c_max.min(0.0);
    if c_min < f32::MAX && c_max - c_min < step.abs() * alike {
        step.max(-min_cur)
    } else {
        0.0
    }
}

/// Applies point impulses with tree-summed torques so four symmetric corners cancel to exact zero.
fn apply_point_pushes(pair: &Pair, both: &mut Both, t: &Touch, more: &[f32; POINTS]) {
    let n = t.count;
    let mut force = Vec3::ZERO;
    let mut torque_a = [Vec3::ZERO; POINTS];
    let mut torque_b = [Vec3::ZERO; POINTS];
    for i in 0..n {
        let p = t.normal * more[i];
        force += p;
        torque_a[i] = t.points[i].a.cross(p);
        torque_b[i] = t.points[i].b.cross(p);
    }
    let (ta, tb) = match n {
        1 => (torque_a[0], torque_b[0]),
        2 => (torque_a[0] + torque_a[1], torque_b[0] + torque_b[1]),
        3 => (
            torque_a[0] + torque_a[1] + torque_a[2],
            torque_b[0] + torque_b[1] + torque_b[2],
        ),
        _ => (
            (torque_a[0] + torque_a[1]) + (torque_a[2] + torque_a[3]),
            (torque_b[0] + torque_b[1]) + (torque_b[2] + torque_b[3]),
        ),
    };
    both.a.velocity -= force * pair.masses[0];
    both.b.velocity += force * pair.masses[1];
    both.a.spin -= pair.inertias[0].times(ta);
    both.b.spin += pair.inertias[1].times(tb);
}

/// Matches `wide::push_points`.
fn push_points_plain(pair: &Pair, both: &mut Both, t: &mut Touch, limits: &[[f32; POINTS]; 2]) {
    let n = t.count;
    let mut speeds = [0.0f32; POINTS];
    let mut olds = [0.0f32; POINTS];
    for i in 0..n {
        let p = &t.points[i];
        speeds[i] = both.speed(p.a, p.b).dot(t.normal);
        olds[i] = p.push;
    }

    if n == 1 {
        let new = (limits[0][0] - limits[1][0] * speeds[0]).max(0.0);
        let more = [new - olds[0], 0.0, 0.0, 0.0];
        t.points[0].push = new;
        apply_point_pushes(pair, both, t, &more);
        return;
    }

    let pairs = pair_couplings(pair, t);
    let mut active = [false; POINTS];
    let mut off = [0.0f32; POINTS];
    let mut c_each = [0.0f32; POINTS];
    for j in 0..n {
        active[j] = limits[1][j] > 0.0;
        off[j] = row_off_plain(&pairs, n, j);
        let denom = (1.0 + limits[1][j] * off[j]).max(0.5);
        let d = (limits[0][j] - limits[1][j] * speeds[j]).max(0.0) - olds[j];
        c_each[j] = d / denom;
    }
    let common = common_step_plain(&c_each, &olds, &active, n, t.alike);

    let (mut delta, mut more) = ([0.0f32; POINTS], [0.0f32; POINTS]);
    for j in 0..n {
        let base = olds[j] + if active[j] { common } else { 0.0 };
        let mut speed = speeds[j] + common * off[j];
        for (i, &di) in delta.iter().enumerate().take(j) {
            speed += pairs[j * (j - 1) / 2 + i] * di;
        }
        let new = (limits[0][j] - limits[1][j] * speed).max(0.0);
        delta[j] = new - base;
        t.points[j].push = new;
    }
    let passes = if t.hard { PASSES } else { 0 };
    for pass in 0..passes {
        for i in 0..n {
            let j = if pass % 2 == 0 { n - 1 - i } else { i };
            let base = olds[j] + if active[j] { common } else { 0.0 };
            let mut speed = speeds[j] + common * off[j];
            for i in (0..n).filter(|&i| i != j) {
                let (high, low) = (i.max(j), i.min(j));
                speed += pairs[high * (high - 1) / 2 + low] * delta[i];
            }
            let new = (limits[0][j] - limits[1][j] * speed).max(0.0);
            delta[j] = new - base;
            t.points[j].push = new;
        }
    }
    for j in 0..n {
        more[j] = t.points[j].push - olds[j];
    }
    apply_point_pushes(pair, both, t, &more);
}

/// Matches `wide::bounce_points`.
fn bounce_points_plain(pair: &Pair, both: &mut Both, t: &mut Touch, step: &Step) {
    let n = t.count;
    let mut speeds = [0.0f32; POINTS];
    let mut olds = [0.0f32; POINTS];
    let mut stoppings = [0.0f32; POINTS];
    let mut backs = [0.0f32; POINTS];
    let mut biases = [0.0f32; POINTS];
    let mut masses = [0.0f32; POINTS];
    let mut flies = [false; POINTS];
    for j in 0..n {
        let p = &t.points[j];
        olds[j] = p.push;
        backs[j] = p.bounced;
        stoppings[j] = p.total - p.bounced;
        flies[j] = p.speed < -BOUNCE_SPEED && stoppings[j] > 0.0;
        biases[j] = if flies[j] {
            pair.bounce * p.speed
        } else {
            (both.gap(pair, t.normal, p) * step.per_h).max(0.0)
        };
        masses[j] = p.mass;
        speeds[j] = both.speed(p.a, p.b).dot(t.normal);
    }

    if n == 1 {
        let mut more = (olds[0] - masses[0] * (speeds[0] + biases[0])).max(0.0) - olds[0];
        let stops = (-masses[0] * speeds[0]).max(0.0).min(more.max(0.0));
        if flies[0] {
            let most = (pair.bounce * (stoppings[0] + stops) - backs[0]).max(0.0);
            more = more.min(stops + most);
        }
        t.points[0].push += more;
        t.points[0].bounced += more - stops;
        t.points[0].total += more;
        apply_point_pushes(pair, both, t, &[more, 0.0, 0.0, 0.0]);
        return;
    }

    let pairs = pair_couplings(pair, t);
    let mut active = [false; POINTS];
    let mut off = [0.0f32; POINTS];
    let mut c_each = [0.0f32; POINTS];
    for j in 0..n {
        active[j] = masses[j] > 0.0;
        off[j] = row_off_plain(&pairs, n, j);
        let denom = (1.0 + masses[j] * off[j]).max(0.5);
        let unc = (olds[j] - masses[j] * (speeds[j] + biases[j])).max(0.0) - olds[j];
        let stops = (-masses[j] * speeds[j]).max(0.0).min(unc.max(0.0));
        let target = if flies[j] {
            let most = (pair.bounce * (stoppings[j] + stops) - backs[j]).max(0.0);
            unc.min(stops + most)
        } else {
            unc
        };
        c_each[j] = target / denom;
    }
    let common = common_step_plain(&c_each, &olds, &active, n, f32::MAX);

    let (mut gave, mut delta) = ([0.0f32; POINTS], [0.0f32; POINTS]);
    for j in 0..n {
        let g0 = if active[j] { common } else { 0.0 };
        let mut speed = speeds[j] + common * off[j];
        for (i, &di) in delta.iter().enumerate().take(j) {
            speed += pairs[j * (j - 1) / 2 + i] * di;
        }
        let mut more = (olds[j] - masses[j] * (speed + biases[j])).max(0.0) - olds[j];
        let stops = (-masses[j] * speed).max(0.0).min(more.max(0.0));
        if flies[j] {
            let most = (pair.bounce * (stoppings[j] + stops) - backs[j]).max(0.0);
            more = more.min(stops + most);
        }
        delta[j] = more - g0;
        gave[j] = more;
        t.points[j].push += more;
        t.points[j].bounced += more - stops;
        t.points[j].total += more;
    }
    apply_point_pushes(pair, both, t, &gave);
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
fn halfway(pair: &Pair, both: &Both, normal: Vec3, arms: [Vec3; 2]) -> Vec3 {
    let mut far = Vec3::ZERO;
    for (i, state) in [&both.a, &both.b].into_iter().enumerate() {
        if pair.ahead || pair.masses[1 - i] != 0.0 || state.flags & flag::JOINTED != 0 {
            continue;
        }
        let (by, arm) = (
            state.spin * (0.5 * pair.dt),
            arms[i] - normal * pair.cores[i],
        );
        if let Some(axle) = pair.axles[i] {
            let there = axle + by.cross(axle);
            let there = there * one_over(there.length());
            far += swung(axle, there - axle, arm);
        } else if state.flags & flag::ON_BALLS != 0 {
            far += turned_by(by, arm);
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
    let halfway = halfway(pair, both, normal, t.middle);
    t.middle = t.middle.map(|m| m + halfway);
    for p in &mut t.points[..t.count] {
        (p.a, p.b) = (p.a + halfway, p.b + halfway);
        p.speed = both.speed(p.a, p.b).dot(normal);
    }
    let speeds = t.points[..t.count].iter().map(|p| -p.speed);
    let fixed = pair.masses[0].min(pair.masses[1]) <= 0.0;
    t.hard = !fixed && speeds.fold(m.pushes.met, f32::max) > HARD_LANDING;
    t.alike = if fixed {
        f32::MAX
    } else if t.hard {
        ALIKE
    } else {
        0.0
    };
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
    let normal = t.normal;
    let went = |arms: [Vec3; 2]| {
        let by = both.went(pair, normal, arms)[with];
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
    t.friction_mass = if det > 0.0 {
        [yy / det, -xy / det, xx / det]
    } else {
        [0.0; 3]
    };
    t.twist_mass = one_over(heavy(normal, normal, normal, normal));
}
