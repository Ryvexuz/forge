//! Single bodies that rest while others of their heap move, with `Config::rest_alone`.

use crate::common::*;
use bodies::body::{BodyId, Kind};
use bodies::joint::{Fixed, JointKind};
use bodies::math::Vec3;
use bodies::world::{Config, NewJoint, World};

fn world_of(rest_alone: bool) -> World {
    let config = Config {
        rest_alone,
        ..Config::default()
    };
    World::new(config).expect("a world")
}

fn awake(world: &World, id: BodyId) -> bool {
    world.body(id).expect("it is there").is_awake()
}

/// A heavy plank with a tower on one end and a ball that never rests on the other.
struct Plank {
    world: World,
    tower: Vec<BodyId>,
    ball: BodyId,
}

impl Plank {
    fn new(rest_alone: bool) -> Self {
        let mut world = world_of(rest_alone);
        floor(&mut world);
        add(
            &mut world,
            &dynamic(at(0.0, 0.1, 0.0)),
            cube(v(5.0, 0.1, 1.0)),
        );
        let ball = add(&mut world, &dynamic(at(4.0, 0.5, 0.0)), ball(0.3)).0;
        let box_ = |i| dynamic(at(-4.0, 0.7 + i as f32, 0.0));
        let tower = (0..5).map(|i| add(&mut world, &box_(i), cube(Vec3::splat(0.5))).0);
        let tower = tower.collect();
        let mut plank = Self { world, tower, ball };
        plank.roll(180);
        plank
    }

    /// The ball goes to and fro.
    fn roll(&mut self, count: usize) {
        for i in 0..count {
            let speed = if i / 30 % 2 == 0 { 0.5 } else { -0.5 };
            let spin = v(0.0, 0.0, -speed / 0.3);
            (self.world.set_velocity(self.ball, v(speed, 0.0, 0.0), spin)).expect("it is there");
            steps(&mut self.world, 1);
            self.world.check();
        }
    }
}

#[test]
fn a_tower_rests_beside_a_ball_that_rolls() {
    for alone in [true, false] {
        let mut plank = Plank::new(alone);
        for _ in 0..4 {
            plank.roll(60);
            assert!(awake(&plank.world, plank.ball));
            let up = plank.tower.iter().filter(|&&id| awake(&plank.world, id));
            assert_eq!(up.count(), if alone { 0 } else { 5 });
        }
        for (i, &id) in plank.tower.iter().enumerate() {
            let off = (height(&plank.world, id) - 0.7 - i as f32).abs();
            assert!(off < 0.01, "box {i} is {off} off");
        }
    }
}

#[test]
fn what_rests_on_something_that_goes_falls() {
    let mut plank = Plank::new(true);
    let top = plank.tower[4];
    assert!(!awake(&plank.world, top));
    plank
        .world
        .remove_body(plank.tower[0])
        .expect("it is there");
    plank.roll(90);
    let now = height(&plank.world, top);
    assert!((now - 3.7).abs() < 0.02, "it is at {now}");

    // One that is pulled out slowly from under it, by nobody who touches the tower.
    let mut plank = Plank::new(true);
    let below = plank.tower[0];
    for _ in 0..240 {
        plank
            .world
            .set_velocity(below, v(0.0, 0.0, 0.8), Vec3::ZERO)
            .expect("it is there");
        plank.roll(1);
    }
    let now = height(&plank.world, plank.tower[1]);
    assert!(now < 1.3, "the box above is still at {now}");
}

#[test]
fn a_heap_with_a_stirrer_is_mostly_at_rest_and_lies_as_high() {
    let run = |alone| {
        let mut world = world_of(alone);
        heap(&mut world, 400, Vec3::ZERO);
        let one = world.bodies().find(|(_, b)| b.kind == Kind::Dynamic);
        let stirrer = one.expect("a body").0;
        let (mut up, mut level) = (0, 0.0);
        for i in 0..900 {
            let way = if i / 20 % 2 == 0 { 1.0 } else { -1.0 };
            let _ = world.add_torque(stirrer, v(0.0, 0.0, way * 40.0));
            steps(&mut world, 1);
            if i % 50 == 0 {
                world.check();
            }
            if i >= 600 {
                up += world.awake().count();
            }
        }
        for (_, body) in world.bodies().filter(|(_, b)| b.kind == Kind::Dynamic) {
            level += body.pose.at.y / 400.0;
        }
        (up / 300, level)
    };
    let (alone, together) = (run(true), run(false));
    println!("awake and height: {alone:?} alone, {together:?} together");
    assert!(alone.0 * 3 < together.0, "{alone:?} {together:?}");
    assert!(
        (alone.1 - together.1).abs() < 0.05,
        "{alone:?} {together:?}"
    );
}

#[test]
fn a_hit_goes_through_a_sleeping_row() {
    let run = |alone| {
        let mut world = world_of(alone);
        floor(&mut world);
        let place = |x| dynamic(at(x, 0.5, 0.0));
        for i in 0..14 {
            add(&mut world, &place(i as f32), cube(Vec3::splat(0.5)));
        }
        steps(&mut world, 120);
        assert_eq!(world.awake().count(), 0);
        let mut hammer = place(-2.0);
        hammer.velocity = v(12.0, 0.0, 0.0);
        add(&mut world, &hammer, cube(Vec3::splat(0.5)));
        let mut speeds = Vec::new();
        for _ in 0..16 {
            steps(&mut world, 1);
            let bodies = world.bodies().filter(|(_, b)| b.kind == Kind::Dynamic);
            speeds.push(bodies.map(|(_, b)| b.velocity.x).sum::<f32>());
        }
        world.check();
        speeds
    };
    let (alone, together) = (run(true), run(false));
    for (a, b) in alone.iter().zip(&together) {
        assert!(
            (a - b).abs() < 0.3,
            "{alone:.2?} alone, {together:.2?} together"
        );
    }
}

/// The first took the second along over their new joint, but not the island of the second.
#[test]
fn two_that_sleep_can_be_joined() {
    for start in 0..12 {
        let (alone, turned, heap) = (start % 2 == 0, start / 2 % 2 == 0, start / 4);
        let mut world = world_of(alone);
        floor(&mut world);
        let mut tower = |x: f32, count: usize| {
            let box_ = |i| dynamic(at(x, 0.5 + i as f32, 0.013 * start as f32));
            let tower = (0..count).map(|i| add(&mut world, &box_(i), cube(Vec3::splat(0.5))).0);
            tower.collect::<Vec<_>>()
        };
        let mut two = [tower(-1.0, 1 + heap), tower(1.0, 3 - heap)];
        steps(&mut world, 240);
        let all: Vec<_> = two.iter().flatten().copied().collect();
        assert!(all.iter().all(|&id| !awake(&world, id)), "start {start}");
        if turned {
            two.reverse();
        }
        let [a, b] = [two[0][0], two[1][0]];
        let side = if turned { -1.0 } else { 1.0 };
        let frames = [at(side, 0.0, 0.0), at(-side, 0.0, 0.0)];
        let kind = JointKind::Fixed(Fixed::new());
        let joint = world.add_joint(&NewJoint::new(Some(a), b, frames, kind));
        joint.expect("a joint");
        world.check();
        assert!(awake(&world, a) && awake(&world, b), "start {start}");
        for _ in 0..240 {
            steps(&mut world, 1);
            world.check();
        }
        assert!(all.iter().all(|&id| !awake(&world, id)), "start {start}");
        // The joint holds.
        world.set_velocity(a, v(0.0, 3.0, 2.0), Vec3::ZERO).unwrap();
        steps(&mut world, 30);
        let [one, other] = [a, b].map(|id| world.body(id).expect("a body").pose);
        let off = one.point(v(side, 0.0, 0.0)) - other.point(v(-side, 0.0, 0.0));
        assert!(off.length() < 0.01, "start {start}: {off:?}");
    }
}
