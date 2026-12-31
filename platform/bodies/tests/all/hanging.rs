//! Bodies that hang on joints.

use crate::common::*;
use bodies::body::{BodyId, flag};
use bodies::events::Event;
use bodies::joint::{Ball, JointKind};
use bodies::world::{NewBody, NewJoint, World};

/// A chain that hangs from the world.
fn chain(world: &mut World, links: usize, break_force: f32) -> Vec<BodyId> {
    let mut all: Vec<BodyId> = Vec::new();
    for i in 0..links {
        let place = v(0.5 + i as f32, 10.0, 0.0);
        let link = dynamic(at(place.x, place.y, place.z));
        let link = add(world, &link, cube(v(0.45, 0.1, 0.1))).0;
        let above = all.last().copied();
        let end = if above.is_some() {
            v(0.5, 0.0, 0.0)
        } else {
            v(0.0, 10.0, 0.0)
        };
        let frames = [at(end.x, end.y, end.z), at(-0.5, 0.0, 0.0)];
        let mut joint = NewJoint::new(above, link, frames, JointKind::Ball(Ball::default()));
        joint.break_force = break_force;
        world.add_joint(&joint).unwrap();
        all.push(link);
    }
    all
}

#[test]
fn a_chain_hangs_and_wakes_as_one() {
    let mut world = world();
    let links = chain(&mut world, 6, f32::INFINITY);
    for _ in 0..600 {
        world.step(DT).unwrap();
    }
    world.check();
    let last = world.body(links[5]).unwrap();
    assert!(last.pose.at.y < 9.0, "it swung down: {:?}", last.pose.at);
    world.remove_body(links[2]).unwrap();
    world.check();
    // Whatever the three below do, their middle goes on as a stone would.
    let middle = |world: &World| {
        let of = |id: &BodyId| world.body(*id).map(|b| (b.pose.at.y, b.velocity.y));
        let three = links[3..].iter().filter_map(of);
        three.fold((0.0, 0.0), |sum, (y, speed)| {
            (sum.0 + y / 3.0, sum.1 + speed / 3.0)
        })
    };
    let (from, speed) = middle(&world);
    steps(&mut world, 60);
    world.check();
    let (to, expected) = (middle(&world).0, from + speed - 0.5 * 9.81);
    assert!(
        (to - expected).abs() < 0.1,
        "what hung below falls to {to}, not {expected}"
    );
    let above = height(&world, links[1]);
    assert!(above > 7.0, "what is above still hangs: {above}");
}

#[test]
fn a_joint_tells_what_it_carries() {
    let mut world = world();
    let light = dynamic(at(0.0, 9.0, 0.0));
    let weight = add(&mut world, &light, cube(v(0.1, 0.1, 0.1))).0;
    let frames = [at(0.0, 10.0, 0.0), at(0.0, 1.0, 0.0)];
    let kind = JointKind::Ball(Ball::default());
    let joint = world
        .add_joint(&NewJoint::new(None, weight, frames, kind))
        .unwrap();
    // It goes on carrying while it sleeps.
    for _ in 0..3 {
        steps(&mut world, 60);
        let (force, _) = world.joint_load(joint).unwrap();
        assert!(
            (force - v(0.0, 8.0 * 9.81, 0.0)).length() < 0.5,
            "8 kg are {force:?}"
        );
    }
    world.remove_joint(joint).unwrap();
    assert_eq!(world.joint_load(joint), None);
}

#[test]
fn a_joint_breaks_and_says_so() {
    let mut world = world();
    let links = chain(&mut world, 1, 100.0);
    // Let go while it is level it pulls with a quarter of its weight, which is 353 N…
    steps(&mut world, 1);
    assert_eq!(world.events(), []);
    // …and with two and a half times as much when it hangs straight.
    let broke = (0..60).any(|_| {
        steps(&mut world, 1);
        let mut events = world.events().iter();
        events.any(|e| matches!(e, Event::Broke { force, .. } if *force > 100.0))
    });
    assert!(broke, "36 kg swing on 100 N");
    assert_eq!(world.joints_of(links[0]).count(), 0);
    world.check();
}

/// A chain of 2,000 links falls flat on the ground, so that all of them are stopped at once. No joint
/// opens by that, and none sinks in.
#[test]
fn a_very_long_chain_is_stopped_as_one() {
    let links = 2000;
    let mut world = world();
    let half = 0.5 * links as f32;
    let floor = add(
        &mut world,
        &NewBody::default(),
        cube(v(half + 9.0, 0.5, 9.0)),
    )
    .0;
    let mut all: Vec<BodyId> = Vec::new();
    for i in 0..links {
        let link = NewBody {
            velocity: v(0.0, -25.0, 0.0),
            ..dynamic(at(0.5 + i as f32 - half, 1.0, 0.0))
        };
        let link = add(&mut world, &link, cube(v(0.45, 0.05, 0.05))).0;
        if let Some(&above) = all.last() {
            let frames = [at(0.5, 0.0, 0.0), at(-0.5, 0.0, 0.0)];
            let kind = JointKind::Ball(Ball::default());
            world
                .add_joint(&NewJoint::new(Some(above), link, frames, kind))
                .unwrap();
        }
        all.push(link);
    }
    let mut stopped = 0;
    for _ in 0..30 {
        steps(&mut world, 1);
        let flags = |id: &&BodyId| world.body(**id).unwrap().flags & flag::STOPPED != 0;
        stopped = stopped.max(all.iter().filter(flags).count());
        for pair in all.windows(2) {
            let [a, b] = [0, 1].map(|i| world.body(pair[i]).unwrap().pose);
            let gap = a
                .point(v(0.5, 0.0, 0.0))
                .distance(b.point(v(-0.5, 0.0, 0.0)));
            assert!(gap < 0.03, "a joint is {gap} open");
            assert!(a.at.y > 0.5, "a link is in the ground: {:?}", a.at);
        }
    }
    assert!(world.contacts_of(floor).count() >= links);
    assert!(stopped > links / 2, "only {stopped} were stopped");
}
