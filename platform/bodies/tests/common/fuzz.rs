//! Worlds in which anything happens at random: bodies of all shapes and joints of all kinds come, change and go,
//! somebody pushes, carries and locks them, and asks what is where. After every step all lists of the world have
//! to fit together, nothing may be faster than the world allows, and everything has to be a number.
//!
//! What it does is not sensible. Joints are put where they tear at each other, on bodies that can hardly move.
#![allow(dead_code)]

use std::collections::BTreeSet;
use std::sync::Arc;

use bodies::body::{Body, BodyId, Kind};
use bodies::cast::Cast;
use bodies::collider::{ColliderId, Filter, Material};
use bodies::events::Event;
use bodies::hull::Hull;
use bodies::joint::{
    AxisMotion, Ball, Distance, Drive, Fixed, Free, Gear, Hinge, JointKind, Muscle, Pulley,
    RackAndPinion, Slider, SwingTwist,
};
use bodies::math::{Pose, Quat, Vec3};
use bodies::round::Round;
use bodies::shape::{Capsule, Shape, Sphere};
use bodies::surface::{Height, Mesh};
use bodies::world::{Config, JointId, NewBody, NewCollider, NewJoint, Weight, World};
use threads::Pool;

/// What became of a world.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Played {
    /// In metres per second.
    pub fastest: f32,
    /// Every bit of where all bodies were after each step and how they moved, in one number.
    pub sum: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Things of about a metre.
    Plain,
    /// The same 14 kilometres from the middle of the world.
    Far,
    /// Each world with things of another size, from a centimetre to sixty metres.
    Sizes,
    /// Now and then a number is not one, or endless, or absurd. The world refuses it or can live with it.
    Odd,
}

pub const MODES: [(&str, Mode); 4] = [
    ("plain", Mode::Plain),
    ("far", Mode::Far),
    ("sizes", Mode::Sizes),
    ("odd", Mode::Odd),
];

const ODD: [f32; 22] = [
    f32::NAN,
    f32::INFINITY,
    f32::NEG_INFINITY,
    f32::MAX,
    f32::MIN,
    1e30,
    -1e30,
    1e20,
    1e15,
    -1e12,
    1e9,
    9.9e6,
    -9.9e6,
    1e5,
    -1.0,
    0.0,
    -0.0,
    1e-5,
    1e-9,
    1e-20,
    1e-42,
    f32::MIN_POSITIVE,
];

/// Numbers that look random and are the same every time.
struct Any {
    state: u64,
    /// One in so many is odd, or none.
    odd: Option<u64>,
    /// How large things are.
    size: f32,
}

impl Any {
    fn next(&mut self) -> u64 {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 7;
        self.state ^= self.state << 17;
        self.state.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, end: usize) -> usize {
        ((self.next() >> 32) % end as u64) as usize
    }

    /// Once in so many times.
    fn once_in(&mut self, times: usize) -> bool {
        self.below(times) == 0
    }

    fn of<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())]
    }

    fn number(&mut self, from: f32, to: f32) -> f32 {
        let part = (self.next() >> 40) as f32 / (1u64 << 24) as f32;
        if let Some(times) = self.odd
            && self.next().is_multiple_of(times)
        {
            return self.of(&ODD);
        }
        from + (to - from) * part
    }

    fn vector(&mut self, most: f32) -> Vec3 {
        let [x, y, z] = [0; 3].map(|_| self.number(-most, most));
        Vec3::new(x, y, z)
    }

    fn turn(&mut self) -> Quat {
        match self.below(4) {
            0 => Quat::IDENTITY,
            1 => {
                let quarters = self.below(4) as f32;
                Quat::from_axis_angle(Vec3::Y, std::f32::consts::FRAC_PI_2 * quarters)
            }
            _ => {
                let axis = self.vector(1.0) + Vec3::Y * 1e-3;
                let angle = self.number(-3.1, 3.1);
                Quat::from_axis_angle(axis.try_normalize(1e-6).unwrap_or(Vec3::X), angle)
            }
        }
    }

    /// Two numbers, the lower one first.
    fn limits(&mut self, most: f32) -> [f32; 2] {
        let [a, b] = [0; 2].map(|_| self.number(-most, most));
        [a.min(b), a.max(b)]
    }

    fn shape(&mut self, solid: bool) -> Option<Shape> {
        let s = self.size;
        let centre = if self.once_in(3) {
            self.vector(0.3 * s)
        } else {
            Vec3::ZERO
        };
        let pose = Pose::new(centre, self.turn());
        let round = |any: &mut Self| (any.number(0.1, 0.6) * s, any.number(0.05, 0.8) * s);
        Some(match self.below(if solid { 9 } else { 12 }) {
            0 => Shape::Sphere(Sphere {
                centre,
                radius: self.number(0.1, 0.8) * s,
            }),
            1 => Shape::Capsule(Capsule {
                a: centre,
                b: centre + self.vector(s),
                radius: self.number(0.05, 0.4) * s,
            }),
            2 | 3 => {
                let [x, y, z] = [0; 3].map(|_| self.number(0.05, 1.0));
                Shape::Hull(Arc::new(Hull::cube(Vec3::new(x, y, z) * s).ok()?))
            }
            4 => {
                let count = 4 + self.below(20);
                let points: Vec<Vec3> = (0..count).map(|_| centre + self.vector(0.7 * s)).collect();
                Shape::Hull(Arc::new(Hull::of(&points).ok()?))
            }
            5 => {
                let (radius, half) = round(self);
                let sides = 3 + self.below(30);
                Shape::Hull(Arc::new(Hull::cylinder(radius, half, sides).ok()?))
            }
            6 => {
                let (radius, half) = round(self);
                Shape::Round(Arc::new(Round::cylinder(radius, half, pose).ok()?))
            }
            7 => {
                let (radius, half) = round(self);
                Shape::Round(Arc::new(Round::cone(radius, half, pose).ok()?))
            }
            8 if self.once_in(6) => {
                let point = |any: &mut Self| (any.vector(1.0) + Vec3::X * 1e-3).try_normalize(1e-9);
                let points: Option<Vec<Vec3>> = (0..300).map(|_| point(self)).collect();
                let points: Vec<Vec3> = points?.into_iter().map(|p| p * (0.7 * s)).collect();
                Shape::hull(&points).ok()?
            }
            8 => return self.shape(true),
            9 | 10 => self.mesh()?,
            _ => {
                let hole = |any: &mut Self| any.once_in(20);
                let heights: Vec<f32> = (0..36)
                    .map(|_| match hole(self) {
                        true => f32::NAN,
                        false => self.number(0.0, 1.0),
                    })
                    .collect();
                let size = Vec3::new(5.0, 1.0, 5.0) * s;
                Shape::Height(Arc::new(Height::new(&heights, 6, size).ok()?))
            }
        })
    }

    fn mesh(&mut self) -> Option<Shape> {
        const SIDE: usize = 5;
        let s = self.size;
        let points: Vec<Vec3> = (0..SIDE * SIDE)
            .map(|i| {
                let (x, z) = ((i % SIDE) as f32 - 2.0, (i / SIDE) as f32 - 2.0);
                Vec3::new(x * s, self.number(0.0, 0.8 * s), z * s)
            })
            .collect();
        let mut triangles = Vec::new();
        for i in (0..SIDE * (SIDE - 1)).filter(|i| i % SIDE < SIDE - 1) {
            let (i, below) = (i as u32, (i + SIDE) as u32);
            triangles.extend([[i, below, i + 1], [i + 1, below, below + 1]]);
        }
        let mesh = if self.once_in(2) {
            Mesh::new(&points, &triangles)
        } else {
            Mesh::two_sided(&points, &triangles, &[])
        };
        let mut side = || self.number(0.3, 2.0) * if self.once_in(4) { -1.0 } else { 1.0 };
        let scale = Vec3::new(side(), side(), side());
        Some(Shape::Mesh {
            mesh: Arc::new(mesh.ok()?),
            scale,
        })
    }

    fn drive(&mut self) -> Option<Drive> {
        match self.below(3) {
            0 => None,
            1 => Some(Drive::Motor {
                speed: self.number(-10.0, 10.0),
                max_force: self.number(0.0, 1e5),
            }),
            _ => Some(Drive::Spring {
                target: self.number(-1.0, 1.0),
                hertz: self.number(0.1, 60.0),
                damping: self.number(0.0, 3.0),
                max_force: self.once_in(2).then(|| self.number(0.0, 1e4)),
            }),
        }
    }

    fn muscle(&mut self) -> Option<Muscle> {
        self.once_in(2).then(|| Muscle {
            target: self.turn(),
            stiffness: self.number(0.0, 1000.0),
            damping: self.number(0.1, 100.0),
            max_torque: self.number(0.0, 1e4),
        })
    }

    fn axis(&mut self, most: f32) -> AxisMotion {
        match self.below(3) {
            0 => AxisMotion::Free,
            1 => AxisMotion::Locked,
            _ => {
                let [lower, upper] = self.limits(most);
                AxisMotion::Limited { lower, upper }
            }
        }
    }

    fn joint(&mut self) -> JointKind {
        let s = self.size;
        match self.below(13) {
            0 => {
                let mut joint = Fixed::new();
                if self.once_in(2) {
                    joint.linear_hertz = self.number(0.0, 60.0);
                    joint.linear_damping = self.number(0.0, 2.0);
                    joint.angular_hertz = self.number(0.0, 60.0);
                    joint.angular_damping = self.number(0.0, 2.0);
                }
                JointKind::Fixed(joint)
            }
            1 | 2 => {
                let mut joint = Ball::new();
                joint.muscle = self.muscle();
                joint.friction = self.number(0.0, 1.0);
                if self.once_in(3) {
                    joint.motor_velocity = self.vector(10.0);
                    joint.max_motor_torque = self.number(0.0, 1e4);
                }
                JointKind::Ball(joint)
            }
            3 | 4 => {
                let mut joint = Hinge::new();
                joint.limits = self.once_in(2).then(|| self.limits(3.0));
                joint.drive = self.drive();
                if joint.drive.is_none() {
                    joint.muscle = self.muscle();
                }
                joint.friction = self.number(0.0, 1.0);
                JointKind::Hinge(joint)
            }
            5 => {
                let mut joint = Slider::new();
                joint.limits = self.once_in(2).then(|| self.limits(s));
                joint.drive = self.drive();
                JointKind::Slider(joint)
            }
            6 => {
                let long = self.number(0.01, 2.0) * s;
                JointKind::Distance(match self.below(3) {
                    0 => Distance::rod(long),
                    1 => Distance::rope(long),
                    _ => Distance::spring(long, self.number(0.1, 60.0), self.number(0.0, 2.0)),
                })
            }
            7 | 8 => {
                let [y, z] = [0; 2].map(|_| self.number(0.0, 3.0));
                let mut joint = SwingTwist::elliptical(y, z, self.limits(3.0));
                joint.muscle = self.muscle();
                if self.once_in(3) {
                    joint.motor_velocity = self.vector(10.0);
                    joint.max_motor_torque = self.number(0.0, 1e3);
                }
                JointKind::SwingTwist(joint)
            }
            9 => {
                let mut joint = Free::new();
                for i in 0..3 {
                    joint.linear[i] = self.axis(s);
                    joint.angular[i] = self.axis(3.0);
                    joint.linear_drive[i] = self.drive();
                    joint.angular_drive[i] = self.drive();
                }
                joint.muscle = self.muscle();
                JointKind::Free(Box::new(joint))
            }
            10 => JointKind::Gear(Gear::new(self.number(0.1, 5.0))),
            11 => JointKind::RackAndPinion(RackAndPinion::new(self.number(0.1, 5.0))),
            _ => {
                let [a, b] = [0; 2].map(|_| self.vector(5.0 * s));
                let (ratio, longest) = (self.number(0.3, 3.0), self.number(1.0, 10.0) * s);
                JointKind::Pulley(Pulley::new(a, b, ratio, 0.0, longest))
            }
        }
    }
}

/// A world and what is known of it from outside.
struct Play {
    any: Any,
    world: World,
    floor: BodyId,
    /// The middle of all that happens.
    middle: Vec3,
    bodies: Vec<BodyId>,
    /// One that is no more.
    gone: Option<BodyId>,
    joints: Vec<JointId>,
    colliders: Vec<ColliderId>,
    /// Pairs of colliders of which it was told that they touch.
    told: BTreeSet<[ColliderId; 2]>,
}

/// Plays with one world for so many steps. How fast the fastest dynamic body was.
///
/// # Panics
/// If something is wrong with it.
pub fn play(seed: u64, steps: usize, mode: Mode, pool: Pool) -> Played {
    let mut any = Any {
        state: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
        odd: None,
        size: 1.0,
    };
    if mode == Mode::Sizes {
        any.size = any.of(&[0.01, 0.03, 0.2, 5.0, 60.0]);
    }
    let dt = any.of(&[1.0 / 60.0, 1.0 / 60.0, 1.0 / 30.0, 1.0 / 240.0, 0.1]);
    let config = Config {
        substeps: any.of(&[4, 4, 1, 2, 8]),
        sleep: !any.once_in(6),
        rest_alone: !any.once_in(4),
        sweep: !any.once_in(6),
        pool,
        ..Config::default()
    };
    let middle = match mode {
        Mode::Far => Vec3::new(1e4, 0.0, -1e4),
        _ => Vec3::ZERO,
    };
    let mut world = World::new(config).unwrap();
    let half = Vec3::new(20.0, 0.5, 20.0) * any.size;
    let floor = NewBody {
        pose: Pose::new(middle - Vec3::Y * half.y, Quat::IDENTITY),
        ..NewBody::default()
    };
    let floor = world.add_body(&floor).unwrap();
    let shape = Shape::Hull(Arc::new(Hull::cube(half).unwrap()));
    world.add_collider(floor, &NewCollider::new(shape)).unwrap();
    any.odd = (mode == Mode::Odd).then_some(40);
    let mut play = Play {
        any,
        world,
        floor,
        middle,
        bodies: Vec::new(),
        gone: None,
        joints: Vec::new(),
        colliders: Vec::new(),
        told: BTreeSet::new(),
    };
    let mut played = Played {
        fastest: 0.0,
        sum: 0,
    };
    for step in 0..steps {
        for _ in 0..play.any.below(5) {
            play.do_something(step);
        }
        if mode == Mode::Odd && play.any.once_in(10) {
            let odd = play.any.of(&ODD);
            // What happened is told once: after a refused step the news are still those of the last one.
            if play.world.step(odd).is_ok() {
                play.look();
            }
        }
        play.world.step(dt).unwrap();
        played.fastest = played.fastest.max(play.look());
        for (_, body) in play.world.bodies() {
            let turn = body.pose.turn.to_xyzw();
            let all = [body.pose.at, body.velocity, body.spin].map(Vec3::to_array);
            for number in all.iter().flatten().chain(&turn) {
                played.sum =
                    (played.sum ^ u64::from(number.to_bits())).wrapping_mul(0x0100_0000_01b3);
            }
        }
    }
    played
}

impl Play {
    /// Whether all is well after a step, and how fast the fastest is.
    fn look(&mut self) -> f32 {
        self.world.check();
        for event in self.world.events() {
            match event {
                Event::Began { pair, blow } => {
                    assert!(self.told.insert(pair.colliders), "began twice: {pair:?}");
                    let fine = blow.at.is_finite() && blow.impulse.is_finite();
                    assert!(fine && blow.speed.is_finite(), "{blow:?}");
                    assert!(blow.impulse >= 0.0, "{blow:?}");
                }
                Event::Ended { pair } => {
                    assert!(self.told.remove(&pair.colliders), "never began: {pair:?}");
                }
                Event::Broke {
                    joint,
                    force,
                    torque,
                    ..
                } => {
                    assert!(force.is_finite() && torque.is_finite(), "{event:?}");
                    self.joints.retain(|one| one != joint);
                }
            }
        }
        // What ended between two steps is told by the next one, so more may be known than touches.
        for pair in self.world.touching() {
            assert!(self.told.contains(&pair.colliders), "untold: {pair:?}");
        }
        let most = self.world.config().most_speed;
        let mut fastest = 0.0f32;
        for (id, body) in self.world.bodies() {
            let turn = body.pose.turn.to_xyzw();
            assert!(turn.iter().all(|v| v.is_finite()), "{id:?}: {turn:?}");
            if body.kind == Kind::Dynamic {
                fastest = fastest.max(body.velocity.length());
            }
        }
        assert!(fastest <= 1.001 * most, "one moves at {fastest} m/s");
        fastest
    }

    /// One of the bodies, or seldom one that is no more.
    fn some_body(&mut self) -> BodyId {
        if self.bodies.is_empty() || self.any.once_in(40) {
            return self.gone.unwrap_or(self.floor);
        }
        self.any.of(&self.bodies)
    }

    fn do_something(&mut self, step: usize) {
        let s = self.any.size;
        let what = self.any.below(33);
        let (id, other) = (self.some_body(), self.some_body());
        let place = self.middle + (self.any.vector(4.0) + Vec3::Y * 3.5) * s;
        let place = Pose::new(place, self.any.turn());
        let any = &mut self.any;
        let world = &mut self.world;
        // The world may refuse any of it: the body may be no more, or static, or the number odd.
        match what {
            0..=9 if self.bodies.len() < 45 => self.add(place, step as u64),
            10 | 11 if !self.bodies.is_empty() => {
                let id = self.bodies.swap_remove(any.below(self.bodies.len()));
                world.remove_body(id).unwrap();
                assert!(world.remove_body(id).is_err());
                self.gone = Some(id);
            }
            13 => drop(world.set_pose(id, place)),
            14 => {
                let (velocity, spin) = (any.vector(15.0 * s), any.vector(15.0));
                let _ = world.set_velocity(id, velocity, spin);
            }
            15 | 16 => {
                let near = world.body(id).map_or(place, |body| body.pose);
                let to = if any.once_in(3) {
                    place
                } else {
                    let turn = Quat::from_axis_angle(Vec3::Y, 0.05) * near.turn;
                    Pose::new(near.at + any.vector(0.1 * s), turn)
                };
                let _ = world.carry(id, to);
            }
            17 => {
                let kinds = [Kind::Static, Kind::Kinematic, Kind::Dynamic, Kind::Dynamic];
                let _ = world.set_kind(id, any.of(&kinds));
            }
            18 => drop(world.set_locked(id, any.below(64) as u32)),
            19 => {
                let _ = world.set_sleep(id, any.once_in(2), 0.05, any.number(0.0, 0.5));
                let _ = world.set_gravity_scale(id, any.number(-1.0, 2.0));
                let _ = world.set_bullet(id, any.once_in(2));
                let _ = world.set_damping(id, any.number(0.0, 5.0), any.number(0.0, 5.0));
            }
            12 | 20..=22 if !self.colliders.is_empty() => {
                let which = any.below(self.colliders.len());
                self.change(what, which);
            }
            23 => self.push(id),
            24..=26 => self.join(id, other),
            27 if !self.joints.is_empty() => {
                let joint = self.joints.swap_remove(any.below(self.joints.len()));
                world.remove_joint(joint).unwrap();
            }
            28 if !self.joints.is_empty() => {
                let joint = any.of(&self.joints);
                let _ = world.set_joint(joint, any.joint());
            }
            29 => drop(world.set_passing(id, other, !any.once_in(3))),
            30 => drop(world.sleep(id)),
            31 => {
                let _ = world.wake(id);
                if any.once_in(10) {
                    let _ = world.set_gravity(any.vector(10.0));
                }
            }
            32 if any.once_in(6) => *world = world.clone(),
            _ => self.ask(&place),
        }
        // Bodies take their joints and colliders along.
        self.joints.retain(|&id| self.world.joint(id).is_some());
        self.colliders
            .retain(|&id| self.world.collider(id).is_some());
    }

    fn add(&mut self, pose: Pose, user: u64) {
        let (s, any) = (self.any.size, &mut self.any);
        let kind = match any.below(9) {
            0 => Kind::Static,
            1 | 2 => Kind::Kinematic,
            _ => Kind::Dynamic,
        };
        let new = NewBody {
            kind,
            pose,
            velocity: any.vector(10.0 * s),
            spin: any.vector(10.0),
            gravity_scale: any.number(-0.2, 1.5),
            linear_damping: any.number(0.0, 1.0),
            angular_damping: any.number(0.0, 1.0),
            locked: if any.once_in(4) {
                any.below(64) as u32
            } else {
                0
            },
            may_sleep: !any.once_in(6),
            sleep_after: if any.once_in(3) { 0.0 } else { 0.5 },
            bullet: any.once_in(4),
            user,
            ..NewBody::default()
        };
        let id = match self.world.add_body(&new) {
            Ok(id) => id,
            Err(_) if any.odd.is_some() => return,
            Err(error) => panic!("{error}: {new:?}"),
        };
        self.bodies.push(id);
        for _ in 0..any.of(&[0, 1, 1, 1, 1, 2, 3]) {
            let Some(shape) = any.shape(kind == Kind::Dynamic) else {
                continue;
            };
            let mut new = NewCollider::new(shape);
            new.sensor = any.once_in(8);
            new.material = Material {
                friction: any.number(0.0, 1.5),
                bounce: any.of(&[0.0, 0.0, 1.0]) * any.number(0.0, 1.0),
                rolling: any.of(&[0.0, 0.0, 0.0, 0.1]),
                belt: any.vector(3.0) * any.of(&[0.0, 0.0, 0.0, 1.0]),
            };
            new.weight = if any.once_in(4) {
                Weight::Mass(200.0 * s * s * s * 10f32.powf(any.number(-1.5, 1.5)))
            } else {
                Weight::Density(any.number(100.0, 3000.0))
            };
            if any.once_in(10) {
                new.filter = any_filter(any);
            }
            if let Ok(collider) = self.world.add_collider(id, &new) {
                self.colliders.push(collider);
            }
        }
    }

    fn change(&mut self, what: usize, which: usize) {
        let (any, world, id) = (&mut self.any, &mut self.world, self.colliders[which]);
        match what {
            12 => world.remove_collider(id).unwrap(),
            20 => {
                if let Some(shape) = any.shape(true) {
                    let _ = world.set_shape(id, shape, Weight::Density(any.number(1.0, 900.0)));
                }
            }
            21 => {
                let _ = world.set_filter(id, any_filter(any));
                let friction = any.number(0.0, 1.0);
                let new = Material {
                    friction,
                    ..Material::default()
                };
                let _ = world.set_material(id, new);
            }
            _ => {
                let cube = any.size * any.size * any.size;
                let mass = any.number(0.1, 100.0) * cube * any.of(&[0.0, 1.0, 1.0, 1.0]);
                let _ = world.set_weight(id, Weight::Mass(mass));
            }
        }
    }

    fn push(&mut self, id: BodyId) {
        let (s, any, world) = (self.any.size, &mut self.any, &mut self.world);
        let seen = |body: &Body| (body.pose.at, body.inverse_mass);
        let (at, inverse) = world.body(id).map_or((Vec3::ZERO, 0.0), seen);
        let mass = if inverse > 0.0 { 1.0 / inverse } else { 0.0 };
        let point = |any: &mut Any| any.once_in(2).then(|| at + any.vector(0.5 * s));
        let (first, second) = (point(any), point(any));
        let _ = world.add_force(id, any.vector(200.0 * mass * s), first);
        let _ = world.push(id, any.vector(10.0 * mass * s), second);
        let _ = world.add_torque(id, any.vector(100.0 * mass * s * s));
        let _ = world.turn(id, any.vector(mass * s * s));
        let (force, torque) = (10.0 * mass * s, 10.0 * mass * s * s);
        let _ = world.press(id, any.vector(force), any.vector(torque));
    }

    fn join(&mut self, id: BodyId, other: BodyId) {
        let (any, world) = (&mut self.any, &mut self.world);
        let poses = [id, other].map(|id| world.body(id).map(|body| body.pose));
        let mut frames = [0; 2].map(|_| Pose::new(any.vector(0.5 * any.size), any.turn()));
        if let [Some(a), Some(b)] = poses
            && !any.once_in(4)
        {
            // In the middle between the two, as they are now.
            let at = Pose::new((a.at + b.at) * 0.5, any.turn());
            frames = [a, b].map(|pose| {
                let back = pose.turn.conjugate();
                let turn = (back * at.turn).normalize();
                Pose::new(back.rotate_vec(at.at - pose.at), turn)
            });
        }
        let first = (!any.once_in(5)).then_some(id);
        let mut new = NewJoint::new(first, other, frames, any.joint());
        new.collide = any.once_in(3);
        if any.once_in(3) {
            new.break_force = any.number(0.0, 5000.0);
            new.break_torque = any.number(0.0, 5000.0);
        }
        if any.once_in(4) {
            new.softness = Some((any.number(0.0, 60.0), any.number(0.0, 5.0)));
        }
        if let Ok(joint) = world.add_joint(&new) {
            self.joints.push(joint);
        }
    }

    fn ask(&mut self, place: &Pose) {
        let (s, any) = (self.any.size, &mut self.any);
        let space = self.world.space();
        let way = any.vector(5.0 * s);
        let most = any.number(0.5, 1.0);
        if let Some(found) = space.ray(place.at, way, most, |_, _| true) {
            assert!(found.hit.normal.is_finite(), "{found:?}");
        }
        let _ = space.closest(place.at, 5.0 * s, |_, _| true);
        let Some(shape) = any.shape(true).filter(|shape| shape.check().is_ok()) else {
            return;
        };
        let cast = Cast::new(way, most);
        if let Some(found) = space.cast(&shape, place, &cast, |_, _| true) {
            let fine = found.hit.normal.is_finite() && found.hit.point.is_finite();
            assert!(fine, "{found:?}");
        }
        let (mut touched, mut met) = (Vec::new(), Vec::new());
        space.overlaps(&shape, place, 0.01 * s, |_, _| true, &mut touched);
        space.cast_all(&shape, place, &cast, |_, _| true, &mut met);
        let _ = space.closest_to(&shape, place, 5.0 * s, |_, _| true);
    }
}

fn any_filter(any: &mut Any) -> Filter {
    Filter {
        is: 1 << any.below(2),
        meets: any.below(4) as u32,
        group: any.below(2) as u32,
    }
}
