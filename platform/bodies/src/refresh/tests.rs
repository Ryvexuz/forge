//! Whole small worlds with real shapes, every pair looked at in every step.

use std::sync::Arc;

use threads::Pool;

use super::*;
use crate::NONE;
use crate::collider::{Filter, Material};
use crate::graph::Graph;
use crate::hull::Hull;
use crate::manifold::Cache;
use crate::math::{Aabb, boxed, outside, unit};
use crate::shape::{Capsule, Sphere};
use crate::solver::{Scratch, Solving, solve};
use crate::step::Step;
use crate::team::with;

struct Small {
    bodies: Vec<Body>,
    colliders: Vec<Collider>,
    contacts: Vec<Contact>,
    graph: Graph,
    scratch: Scratch,
    pool: Pool,
    recycled: usize,
}

fn cube(half: Vec3) -> Shape {
    Shape::Hull(Arc::new(Hull::cube(half).unwrap()))
}

fn ball(radius: f32) -> Shape {
    Shape::Sphere(Sphere {
        centre: Vec3::ZERO,
        radius,
    })
}

impl Small {
    fn new() -> Self {
        Self {
            bodies: Vec::new(),
            colliders: Vec::new(),
            contacts: Vec::new(),
            graph: Graph::default(),
            scratch: Scratch::default(),
            pool: Pool::one(),
            recycled: 0,
        }
    }

    /// With a density of zero it stands.
    fn add(&mut self, shape: Shape, at: Vec3, density: f32) -> usize {
        self.put(shape, Pose::new(at, Quat::IDENTITY), density)
    }

    fn put(&mut self, shape: Shape, pose: Pose, density: f32) -> usize {
        let mass = shape.mass(density);
        let (inner, outer) = shape.inner_and_outer(mass.centre);
        let moves = density > 0.0;
        let inverse = mass.inertia.inverse().filter(|_| moves);
        let inverse = inverse.unwrap_or(Mat3::ZERO);
        let index = self.bodies.len() as u32;
        self.bodies.push(Body {
            kind: if moves { Kind::Dynamic } else { Kind::Static },
            flags: 0,
            generation: 0,
            awake: NONE,
            island: NONE,
            pose,
            centre: pose.point(mass.centre),
            local_centre: mass.centre,
            velocity: Vec3::ZERO,
            spin: Vec3::ZERO,
            force: Vec3::ZERO,
            torque: Vec3::ZERO,
            inverse_mass: if moves { 1.0 / mass.mass } else { 0.0 },
            local_inertia: mass.inertia,
            local_inverse_inertia: inverse,
            inverse_inertia: outside(pose.turn, &inverse),
            gravity_scale: 1.0,
            linear_damping: 0.0,
            angular_damping: 0.0,
            last_centre: pose.point(mass.centre),
            last_turn: pose.turn,
            inner,
            roam: 0.0,
            outer,
            sleep_speed: 0.0,
            sleep_after: 0.0,
            still: 0.0,
            colliders: vec![index],
            contacts: Vec::new(),
            joints: Vec::new(),
            user: 0,
            axle: Default::default(),
            whole_turns: 0,
        });
        self.colliders.push(Collider {
            shape,
            mass,
            material: Material::default(),
            materials: Vec::new(),
            filter: Filter::default(),
            body: index,
            generation: 0,
            sensor: false,
            leaf: NONE,
            fat: Aabb {
                min: Vec3::ZERO,
                max: Vec3::ZERO,
            },
            margin: 0.05,
            user: 0,
        });
        for other in 0..index {
            let rank = |i: u32| self.colliders[i as usize].shape.rank();
            let pair = if rank(index) > rank(other) {
                [index, other]
            } else {
                [other, index]
            };
            self.contacts.push(contact(pair));
        }
        index as usize
    }

    fn step(&mut self) {
        for (c, b) in self.colliders.iter_mut().zip(&mut self.bodies) {
            c.fat = boxed(c.shape.bounds(), &b.pose).expand(c.margin);
            b.boxes_changed();
        }
        let mut awake = Vec::new();
        for (i, body) in self.bodies.iter_mut().enumerate() {
            if body.kind != Kind::Static {
                body.awake = awake.len() as u32;
                awake.push(i as u32);
            }
        }
        for i in 0..self.contacts.len() {
            let [a, b] = self.contacts[i].bodies.map(|b| b as usize);
            if self.bodies[a].kind == Kind::Static && self.bodies[b].kind == Kind::Static {
                continue;
            }
            refresh(
                &mut self.contacts[i],
                [&self.colliders[a], &self.colliders[b]],
                [&self.bodies[a], &self.bodies[b]],
                0.0,
            );
            let flags = self.contacts[i].flags;
            self.recycled += usize::from(
                flags & (flag::RECYCLED | flag::TOUCHING) == flag::RECYCLED | flag::TOUCHING,
            );
            let index = i as u32;
            if flags & flag::BEGAN != 0 {
                self.graph
                    .add_contact(&mut self.contacts, index, &self.bodies);
            } else if flags & flag::ENDED != 0 {
                self.graph
                    .remove_contact(&mut self.contacts, index, &self.bodies);
            }
        }
        let step = Step::new(1.0 / 60.0, 4, Vec3::new(0.0, -10.0, 0.0));
        with(&self.pool, |team| {
            solve(Solving {
                joints: &mut [],
                step: &step,
                team,
                bodies: &mut self.bodies,
                awake: &awake,
                resting: &[],
                contacts: &mut self.contacts,
                graph: &self.graph,
                gaps_are_old: true,
                scratch: &mut self.scratch,
            })
        });
    }

    fn run(&mut self, seconds: f32) {
        for _ in 0..(60.0 * seconds) as usize {
            self.step();
        }
    }
}

pub(crate) fn contact(pair: [u32; 2]) -> Contact {
    Contact {
        colliders: pair,
        bodies: pair,
        flags: 0,
        colour: NONE,
        place: NONE,
        brief: 0,
        placed: 0.0,
        in_body: [NONE; 2],
        friction: 0.0,
        bounce: 0.0,
        rolling: 0.0,
        belt: Vec3::ZERO,
        then: Pose::IDENTITY,
        turns: [Quat::IDENTITY; 2],
        cache: Cache::Nothing,
        manifold: Manifold::default(),
        rested: Vec3::ZERO,
        surface: None,
    }
}

fn ground(small: &mut Small) {
    small.add(cube(Vec3::new(50.0, 0.5, 50.0)), Vec3::Y * -0.5, 0.0);
}

#[test]
fn a_tower_of_cubes_stands() {
    let mut small = Small::new();
    ground(&mut small);
    let half = 0.5;
    let boxes: Vec<_> = (0..10)
        .map(|i| {
            small.add(
                cube(Vec3::splat(half)),
                Vec3::Y * (half + 2.0 * half * i as f32),
                100.0,
            )
        })
        .collect();
    small.run(20.0);
    for (i, &b) in boxes.iter().enumerate() {
        let body = &small.bodies[b];
        let height = half + 2.0 * half * i as f32;
        assert!(
            (body.pose.at.y - height).abs() < 0.05,
            "{i}: {:?}",
            body.pose
        );
        assert!(
            body.pose.at.x.abs().max(body.pose.at.z.abs()) < 0.02,
            "{i}: {:?}",
            body.pose
        );
        assert!(body.velocity.length() < 0.01, "{i}: {:?}", body.velocity);
    }
    assert!(small.recycled > 10_000, "{}", small.recycled);
}

#[test]
fn whatever_is_dropped_comes_to_rest_on_the_ground() {
    let mut small = Small::new();
    ground(&mut small);
    let shapes = [
        ball(0.3),
        Shape::Capsule(Capsule {
            a: Vec3::ZERO,
            b: Vec3::new(0.3, 0.4, 0.2),
            radius: 0.15,
        }),
        cube(Vec3::new(0.3, 0.1, 0.5)),
        cube(Vec3::splat(0.2)),
    ];
    let rest = [0.3, 0.15, 0.1, 0.2];
    let mut bodies = Vec::new();
    for i in 0..24usize {
        let turn = unit(Quat::new(
            0.3,
            i as f32 * 0.1 - 1.0,
            0.5,
            0.2 * i as f32 - 2.0,
        ));
        let at = Vec3::new((i % 6) as f32 * 2.0, 1.5, (i / 6) as f32 * 2.0);
        bodies.push(small.put(shapes[i % 4].clone(), Pose::new(at, turn), 500.0));
    }
    small.run(8.0);
    for (i, &b) in bodies.iter().enumerate() {
        let body = &small.bodies[b];
        assert!(
            (body.centre.y - rest[i % 4]).abs() < 0.01,
            "{i}: {:?}",
            body.centre
        );
        // A ball may roll on for ever.
        assert!(
            i % 4 == 0 || body.velocity.length() < 0.02,
            "{i}: {:?}",
            body.velocity
        );
    }
}

#[test]
fn beginning_and_end_are_told_once() {
    let mut small = Small::new();
    ground(&mut small);
    let b = small.add(ball(0.5), Vec3::Y * 1.0, 1.0);
    small.colliders[b].material.bounce = 2.0;
    let (mut began, mut ended) = (0, 0);
    for _ in 0..200 {
        small.step();
        let flags = small.contacts[0].flags;
        began += usize::from(flags & flag::BEGAN != 0);
        ended += usize::from(flags & flag::ENDED != 0);
        assert!(flags & flag::BEGAN == 0 || flags & flag::TOUCHING != 0);
        assert_eq!(flags & flag::TOUCHING != 0, began > ended);
    }
    assert!(began > 1 && began - ended <= 1, "{began} {ended}");
}

#[test]
fn a_box_on_the_ground_keeps_what_was_pushed_while_it_slides() {
    let mut small = Small::new();
    ground(&mut small);
    small.colliders[0].material.friction = 0.0;
    let b = small.add(cube(Vec3::splat(0.5)), Vec3::Y * 0.5, 100.0);
    small.colliders[b].material.friction = 0.0;
    small.run(1.0);
    small.bodies[b].velocity = Vec3::new(5.0, 0.0, 3.0);
    small.bodies[b].spin = Vec3::Y * 2.0;
    for _ in 0..120 {
        small.step();
        // Weight times the length of a substep.
        let all: f32 = small.contacts[0].manifold.pushes.last.iter().sum();
        assert!((all - 1000.0 / 240.0).abs() < 0.05, "{all}");
    }
    assert!(small.bodies[b].centre.x > 9.0);
}

#[test]
fn a_moving_belt_carries_what_lies_on_it() {
    let mut small = Small::new();
    ground(&mut small);
    small.colliders[0].material.belt = Vec3::X * 2.0;
    let b = small.add(cube(Vec3::splat(0.5)), Vec3::Y * 0.5, 100.0);
    small.run(3.0);
    assert!(
        (small.bodies[b].velocity.x - 2.0).abs() < 0.05,
        "{:?}",
        small.bodies[b].velocity
    );
}

#[test]
fn points_far_from_the_middle_of_the_world_are_as_exact_as_poses_are() {
    let far = Vec3::new(8000.0, 300.0, -6000.0);
    let mut small = Small::new();
    small.add(cube(Vec3::new(5.0, 0.5, 5.0)), far, 0.0);
    let b = small.add(cube(Vec3::splat(0.5)), far + Vec3::Y, 100.0);
    small.run(5.0);
    let body = &small.bodies[b];
    assert!(
        (body.centre.y - far.y - 1.0).abs() < 0.02,
        "{:?}",
        body.centre
    );
    assert!(body.velocity.length() < 0.02);
    for i in 0..4 {
        let m = &small.contacts[0].manifold;
        let (a, b) = (m.points[i].a, m.from_second(i));
        assert!(
            (a.y - 0.5).abs() < 0.02 && (b.y + 0.5).abs() < 0.02,
            "{a:?} {b:?}"
        );
    }
}

#[test]
fn a_sensor_feels_only_what_is_inside() {
    let mut small = Small::new();
    small.add(cube(Vec3::splat(1.0)), Vec3::ZERO, 0.0);
    let b = small.add(ball(0.5), Vec3::Y * 1.51, 1.0);
    small.contacts[0].flags |= flag::SENSOR;
    let look = |small: &mut Small, y: f32| {
        small.bodies[b].pose.at.y = y;
        small.bodies[b].centre.y = y;
        for (c, b) in small.colliders.iter_mut().zip(&mut small.bodies) {
            c.fat = boxed(c.shape.bounds(), &b.pose).expand(0.05);
            b.boxes_changed();
        }
        let Small {
            contacts,
            colliders,
            bodies,
            ..
        } = small;
        refresh(
            &mut contacts[0],
            [&colliders[0], &colliders[1]],
            [&bodies[0], &bodies[1]],
            0.0,
        );
        contacts[0].flags & (flag::TOUCHING | flag::BEGAN | flag::ENDED | flag::APART)
    };
    assert_eq!(look(&mut small, 1.51), 0);
    assert_eq!(look(&mut small, 1.49), flag::TOUCHING | flag::BEGAN);
    assert_eq!(look(&mut small, 1.48), flag::TOUCHING);
    assert_eq!(look(&mut small, 1.51), flag::ENDED);
    assert_eq!(look(&mut small, 1.4), flag::TOUCHING | flag::BEGAN);
    assert_eq!(look(&mut small, 9.0), flag::APART | flag::ENDED);
}
