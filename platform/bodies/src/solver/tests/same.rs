//! The solver against itself: eight at once against one after the other, one thread against many, and
//! each kind of instructions against the others, all on tangles made by chance.

use super::super::*;
use super::toy::solve_plainly;
use crate::axle::Axle;
use crate::body::Kind;
use crate::contact::{self, SurfaceContact};
use crate::graph::List;
use crate::joint::{Ball, Fixed, Hinge, JointKind};
use crate::manifold::{Cache, Manifold, Point};
use crate::math::{Mat3, Pose, Quat, square, unit};
use crate::simd::{With, run_with};
use crate::tuning::{MOST_MANIFOLDS, POINTS};

/// Numbers by chance, the same ones for the same seed.
struct Chance(u64);

impl Chance {
    fn next(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(0x5851_f42d_4c95_7f2d)
            .wrapping_add(0x1405_7b7e_f767_814f);
        ((self.0 ^ self.0 >> 18) >> 27) as u32
    }
    fn below(&mut self, n: usize) -> usize {
        self.next() as usize % n
    }
    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
    fn between(&mut self, from: f32, to: f32) -> f32 {
        from + (to - from) * (self.next() >> 8) as f32 / (1 << 24) as f32
    }
    fn vec(&mut self, most: f32) -> Vec3 {
        let mut one = || self.between(-most, most);
        Vec3::new(one(), one(), one())
    }
    fn way(&mut self) -> Vec3 {
        (self.vec(1.0) + Vec3::splat(1e-3)).normalize()
    }
    fn turn(&mut self) -> Quat {
        let v = self.vec(1.0);
        unit(Quat::new(self.between(0.1, 1.0), v.x, v.y, v.z))
    }
}

/// Bodies, and contacts and joints between any of them, whether that could be in space or not.
#[derive(Clone)]
struct Tangle {
    bodies: Vec<Body>,
    awake: Vec<u32>,
    contacts: Vec<Contact>,
    joints: Vec<Joint>,
    graph: Graph,
}

impl Tangle {
    fn new(seed: u64, bodies: usize, contacts: usize, joints: usize) -> Self {
        let mut chance = Chance(seed);
        let mut new = Self {
            bodies: Vec::new(),
            awake: Vec::new(),
            contacts: Vec::new(),
            joints: Vec::new(),
            graph: Graph::default(),
        };
        for i in 0..bodies {
            let kind = match chance.below(20) {
                0 => Kind::Static,
                1 => Kind::Kinematic,
                _ => Kind::Dynamic,
            };
            new.bodies.push(body(&mut chance, kind));
            if kind != Kind::Static {
                new.bodies[i].awake = new.awake.len() as u32;
                new.awake.push(i as u32);
            }
        }
        // Each knows some near it and a few know very many, which fills the overflow.
        let pair = |chance: &mut Chance| {
            let a = if chance.one_in(12) {
                chance.below(3)
            } else {
                chance.below(bodies)
            };
            let b = if chance.one_in(4) {
                chance.below(bodies)
            } else {
                a + 1 + chance.below(8)
            };
            let b = b % bodies;
            if a == b {
                [a as u32, (a as u32 + 1) % bodies as u32]
            } else {
                [a as u32, b as u32]
            }
        };
        while new.contacts.len() < contacts {
            let pair = pair(&mut chance);
            let contact = contact(&mut chance, pair, &new.bodies);
            new.contacts.push(contact);
            let index = new.contacts.len() as u32 - 1;
            new.graph.add_contact(&mut new.contacts, index, &new.bodies);
        }
        while new.joints.len() < joints {
            let mut pair = pair(&mut chance);
            if chance.one_in(8) {
                pair[0] = NONE;
            }
            let frames = [0, 1].map(|_| Pose::new(chance.vec(0.5), chance.turn()));
            let kind = match chance.below(3) {
                0 => JointKind::Ball(Ball::new()),
                1 => JointKind::Hinge(Hinge::new()),
                _ => JointKind::Fixed(Fixed::new()),
            };
            new.joints
                .push(Joint::new(pair, frames, kind).expect("a joint"));
            let index = new.joints.len() as u32 - 1;
            let pushed = pair.map(|i| {
                let body = new.bodies.get(i as usize);
                body.filter(|b| b.kind == Kind::Dynamic).map(|_| i)
            });
            if pushed != [None, None] {
                new.graph.add(List::Joints, index, pushed);
            }
        }
        new
    }

    /// Makes some of them round, and some turn far in a step.
    fn stir(mut self, seed: u64) -> Self {
        let mut chance = Chance(seed);
        for body in self.bodies.iter_mut().filter(|b| b.kind == Kind::Dynamic) {
            body.axle = match chance.below(6) {
                0 => Axle::Ball,
                1 => Axle::about(chance.way()),
                _ => Axle::None,
            };
            let about = body.axle.way().map(|way| body.pose.turn.rotate_vec(way));
            let about = about.unwrap_or_else(|| chance.way());
            body.spin += match chance.below(4) {
                0 => about * 100.0,
                1 => about * 25.0,
                _ => Vec3::ZERO,
            };
        }
        self
    }

    fn step(&mut self, pool: &Pool, scratch: &mut Scratch, solve: fn(Solving)) {
        for body in &mut self.bodies {
            body.force = body.velocity * -3.0;
            body.torque = body.spin * -0.3;
        }
        solve(Solving {
            step: &Step::new(1.0 / 60.0, 4, Vec3::new(0.0, -10.0, 0.0)),
            pool,
            bodies: &mut self.bodies,
            awake: &self.awake,
            resting: &[],
            contacts: &mut self.contacts,
            joints: &mut self.joints,
            graph: &self.graph,
            scratch,
        });
    }

    /// Everything that a step changes, bit by bit.
    fn bits(&self) -> Vec<u32> {
        let mut bits = Vec::new();
        let mut all = |v: Vec3| bits.extend([v.x, v.y, v.z].map(f32::to_bits));
        for body in &self.bodies {
            all(body.velocity);
            all(body.spin);
            all(body.centre);
            all(body.pose.at);
            let q = body.pose.turn;
            all(Vec3::new(q.x, q.y, q.z));
        }
        for m in self.contacts.iter().flat_map(Contact::manifolds) {
            all(m.friction);
            all(m.rolling);
            all(Vec3::new(m.twist, 0.0, 0.0));
            m.points()
                .iter()
                .for_each(|p| all(Vec3::new(p.push, p.total, p.speed)));
        }
        let step = Step::new(1.0 / 60.0, 4, Vec3::ZERO);
        for joint in &self.joints {
            let (force, torque) = joint.load(&step);
            all(force);
            all(torque);
        }
        bits
    }
}

fn body(chance: &mut Chance, kind: Kind) -> Body {
    let mut body = world_body();
    let moves = kind != Kind::Static;
    body.kind = kind;
    body.centre = chance.vec(1.0);
    body.pose = Pose::new(body.centre, chance.turn());
    (body.last_centre, body.last_turn) = (body.centre, body.pose.turn);
    if moves {
        body.velocity = chance.vec(1.0);
        body.spin = chance.vec(1.0);
    }
    if kind == Kind::Dynamic {
        let mass = chance.between(0.5, 5.0);
        body.inverse_mass = 1.0 / mass;
        body.gravity_scale = 1.0;
        let inertia = Vec3::new(
            chance.between(0.1, 0.2),
            chance.between(0.1, 0.2),
            chance.between(0.1, 0.2),
        ) * mass;
        body.local_inertia = Mat3::from_diagonal(inertia);
        body.local_inverse_inertia =
            Mat3::from_diagonal(Vec3::new(1.0 / inertia.x, 1.0 / inertia.y, 1.0 / inertia.z));
        body.inverse_inertia = crate::math::outside(body.pose.turn, &body.local_inverse_inertia);
        if chance.one_in(10) {
            body.linear_damping = 0.5;
            body.angular_damping = 0.7;
        }
        if chance.one_in(10) {
            body.flags |= 1 << chance.below(6);
        }
        if chance.one_in(10) {
            body.flags |= flag::STOPPED;
        }
        if chance.one_in(5) {
            body.flags |= flag::GYROSCOPIC;
        }
    }
    body
}

fn manifold(chance: &mut Chance, [a, b]: [Vec3; 2]) -> Manifold {
    let normal = chance.way();
    let (first, second) = square(normal);
    let middle = (a + b) * 0.5 + chance.vec(0.3);
    let mut m = Manifold {
        normal,
        twist: chance.between(-0.01, 0.01),
        friction: first * chance.between(-0.02, 0.02),
        count: 1 + chance.below(POINTS) as u32,
        ..Manifold::default()
    };
    for (i, p) in m.points_mut().iter_mut().enumerate() {
        let at = middle + first * chance.between(-0.5, 0.5) + second * chance.between(-0.5, 0.5);
        let gap = chance.between(-0.01, 0.02);
        *p = Point {
            a: at - a,
            b: at - b,
            gap,
            base: gap,
            push: chance.between(0.0, 0.05),
            feature: i as u32,
            ..Point::default()
        };
    }
    m
}

fn contact(chance: &mut Chance, bodies: [u32; 2], all: &[Body]) -> Contact {
    let centres = bodies.map(|b| all[b as usize].centre);
    let mut contact = Contact {
        colliders: bodies,
        bodies,
        flags: contact::flag::TOUCHING,
        colour: NONE,
        place: NONE,
        in_body: [NONE; 2],
        friction: chance.between(0.0, 1.0),
        bounce: if chance.one_in(5) {
            chance.between(0.0, 1.0)
        } else {
            0.0
        },
        rolling: if chance.one_in(5) { 0.05 } else { 0.0 },
        belt: if chance.one_in(5) {
            chance.vec(1.0)
        } else {
            Vec3::ZERO
        },
        then: Pose::IDENTITY,
        turns: [Quat::IDENTITY; 2],
        cache: Cache::Nothing,
        manifold: manifold(chance, centres),
        rested: Vec3::ZERO,
        surface: None,
    };
    if chance.one_in(6) {
        let count = 1 + chance.below(MOST_MANIFOLDS);
        let mut surface = SurfaceContact::default();
        surface
            .manifolds
            .extend((0..count).map(|_| manifold(chance, centres)));
        contact.surface = Some(Box::new(surface));
        contact.manifold = Manifold::default();
        contact.flags |= contact::flag::SURFACE;
    }
    contact
}

#[test]
fn eight_at_once_do_what_one_does() {
    for seed in 0..30 {
        let one = Tangle::new(seed, 60, 20 + 8 * seed as usize, 0);
        same(one, 1e-3);
    }
}

#[test]
fn eight_that_spin_do_what_one_does() {
    for seed in 0..30 {
        let one = Tangle::new(seed, 60, 20 + 4 * seed as usize, 0);
        same(one.stir(seed), 1e-3);
    }
}

/// Eight at once is another way to write the same thing, so it may only differ by rounding.
fn same(mut one: Tangle, may: f32) {
    let pool = Pool::one();
    {
        let mut eight = one.clone();
        one.step(&pool, &mut Scratch::default(), solve_plainly);
        eight.step(&pool, &mut Scratch::default(), solve);
        // What is fast has fewer digits behind the point.
        let far = |a: Vec3, b: Vec3| a.distance(b) / (1.0 + a.length());
        let mut most = 0.0f32;
        for (a, b) in one.bodies.iter().zip(&eight.bodies) {
            most = most
                .max(far(a.velocity, b.velocity))
                .max(far(a.spin, b.spin));
            assert!(a.velocity.is_finite() && a.spin.is_finite());
            assert!(far(a.centre, b.centre) < 1e-4);
        }
        let mut pushes = 0.0f32;
        for (a, b) in one.contacts.iter().zip(&eight.contacts) {
            for (a, b) in a.manifolds().iter().zip(b.manifolds()) {
                pushes = pushes
                    .max(far(a.friction, b.friction))
                    .max((a.twist - b.twist).abs());
                pushes = pushes.max(far(a.rolling, b.rolling));
                for (a, b) in a.points().iter().zip(b.points()) {
                    pushes = pushes.max((a.total - b.total).abs());
                    assert!((a.speed - b.speed).abs() < 1e-4);
                }
            }
        }
        assert!(most < may && pushes < may, "{most} {pushes}");
    }
}

#[test]
fn any_number_of_threads_gives_the_same_bits() {
    let start = Tangle::new(7, 700, 2500, 300).stir(7);
    let last = &start.graph.colours()[OVERFLOW];
    assert!(!last.contacts.is_empty() && !last.surfaces.is_empty() && !last.joints.is_empty());
    let run = |threads: usize| {
        let mut tangle = start.clone();
        let (pool, mut scratch) = (Pool::new(threads), Scratch::default());
        for _ in 0..4 {
            tangle.step(&pool, &mut scratch, solve);
        }
        tangle.bits()
    };
    let alone = run(1);
    assert!(alone != start.bits());
    for threads in 2..=12 {
        assert!(alone == run(threads), "{threads} threads");
    }
}

#[test]
fn any_instructions_give_the_same_bits() {
    let start = Tangle::new(8, 200, 600, 60).stir(8);
    let run = |with: With| {
        run_with(with, || {
            let mut tangle = start.clone();
            let mut scratch = Scratch::default();
            for _ in 0..4 {
                tangle.step(&Pool::one(), &mut scratch, solve);
            }
            tangle.bits()
        })
    };
    let widest = run(With::Widest);
    assert!(widest == run(With::Less));
    assert!(widest == run(With::None));
}
