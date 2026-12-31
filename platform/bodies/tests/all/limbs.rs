//! Figures with limbs as thin as a finger, which spin and turn over fast when they strike the ground.

use crate::common::*;
use bodies::body::BodyId;
use bodies::collider::Material;
use bodies::joint::{Ball, Hinge, JointKind, SwingTwist};
use bodies::math::{Pose, Vec3, quat_between, quat_from_axis_angle};
use bodies::world::{NewBody, NewCollider, NewJoint, Weight, World};

const FIGURES: usize = 24;

const TIPS: Vec3 = Vec3::new(0.0, 0.0, -1.4);

/// A flat trunk with a head and two arms, in the pose of someone who tips over. Each number starts it
/// turned and thrown a little otherwise; `shift` further offsets height and yaw across starts.
fn figure_shifted(
    world: &mut World,
    number: usize,
    shift: usize,
    kind: &JointKind,
    spin: Vec3,
) -> [(BodyId, f32); 4] {
    let n = number as f32;
    let s = shift as f32;
    let around = quat_from_axis_angle(Vec3::Y, 0.7 * n + 0.27 * s);
    let place = v(
        4.0 * (number % 6) as f32,
        0.013 * s,
        4.0 * (number / 6) as f32,
    );
    let push = v(0.2 * (number % 5) as f32, 0.0, 0.3 * (number % 3) as f32);
    let mut limb = |mass, middle: Vec3, along: Vec3, shape| {
        let to = around.rotate_vec(along.normalize());
        let turn = quat_between(Vec3::Y, to);
        let body = NewBody {
            velocity: push,
            spin: around.rotate_vec(spin),
            linear_damping: 0.05,
            angular_damping: 1.2,
            ..dynamic(Pose::new(place + around.rotate_vec(middle), turn))
        };
        let id = world.add_body(&body).expect("a body");
        let material = Material {
            friction: 0.8,
            ..Material::default()
        };
        let collider = NewCollider {
            weight: Weight::Mass(mass),
            material,
            ..NewCollider::new(shape)
        };
        world.add_collider(id, &collider).expect("a shape");
        (id, mass)
    };
    let lean = v(0.25, 0.97, 0.0);
    let hang = v(0.27, -0.96, -0.2).normalize();
    let ends = [v(0.08, 1.56, 0.0), v(0.26, 1.18, 0.0), v(-0.2, 1.3, 0.0)];
    let all = [
        limb(67.0, v(0.04, 1.41, 0.0), lean, cube(v(0.11, 0.21, 0.007))),
        limb(0.5, ends[0] + lean * 0.05, lean, capsule(0.055, 0.005)),
        limb(1.1, ends[1] + hang * 0.15, hang, capsule(0.14, 0.005)),
        limb(1.1, ends[2] + hang * 0.15, hang, capsule(0.14, 0.005)),
    ];
    for (i, end) in ends.into_iter().enumerate() {
        let axis = around.rotate_vec(if i == 0 { lean } else { hang });
        let joint = Pose::new(place + around.rotate_vec(end), quat_between(Vec3::X, axis));
        let [a, b] = [all[0].0, all[i + 1].0];
        let frames = [a, b].map(|id| world.body(id).expect("a body").pose.seen(&joint));
        let joint = NewJoint::new(Some(a), b, frames, kind.clone());
        world.add_joint(&joint).expect("a joint");
    }
    all
}

fn figure(world: &mut World, number: usize, kind: &JointKind, spin: Vec3) -> [(BodyId, f32); 4] {
    figure_shifted(world, number, 0, kind, spin)
}

fn kinds() -> [(&'static str, JointKind); 3] {
    let mut hinge = Hinge::new();
    hinge.limits = Some([-0.5, 0.5]);
    [
        (
            "swing",
            JointKind::SwingTwist(SwingTwist::circular(0.9, [-0.5, 0.5])),
        ),
        ("hinge", JointKind::Hinge(hinge)),
        ("ball", JointKind::Ball(Ball::new())),
    ]
}

/// Falling and lying down only ever takes energy from them. When joints pushed limbs with the inertia
/// that these had when the step began, some leapt off the ground at 465 m/s.
#[test]
fn thin_limbs_win_nothing_when_they_strike_the_ground() {
    for (name, kind) in kinds() {
        let mut world = world();
        floor(&mut world);
        let figures: Vec<_> = (0..FIGURES)
            .map(|number| figure(&mut world, number, &kind, TIPS))
            .collect();
        let mut lowest = [f32::MAX; FIGURES];
        let (mut won, mut fastest) = (0.0f32, 0.0f32);
        for _ in 0..240 {
            steps(&mut world, 1);
            for (figure, lowest) in figures.iter().zip(&mut lowest) {
                let energy: f32 = figure
                    .iter()
                    .map(|&(id, mass)| {
                        let body = world.body(id).expect("a body");
                        fastest = fastest.max(body.velocity.length());
                        mass * (10.0 * body.centre.y + 0.5 * body.velocity.length_sq())
                    })
                    .sum();
                won = won.max(energy - *lowest);
                *lowest = lowest.min(energy);
            }
        }
        // They fall with about 950 J and strike the ground at 5 m/s. Pushing apart what overlaps gives
        // some back, 93 J at most.
        assert!(won < 150.0, "{name}: {won} J from nowhere");
        assert!(fastest < 20.0, "{name}: a limb flies off at {fastest} m/s");
    }
}

/// A trunk of 67 kg on an arm as thin as a finger presses the arm into the ground in every step, and the
/// sweep stops the arm in every step. When it put the whole figure back in time for that, the figure
/// weighed nothing and glided over the ground: 108 millimetres in the third second, the middle of all.
///
/// Some are still about to fall then, and a trunk that lies on limbs with free balls at their ends is like a
/// tripod whose legs turn as they like: it stands for seconds and falls off after all. So this counts those that move, from
/// many starts. In the fourth second 0.5 % on balls go further than a centimetre, in Box3D 0.3 %, and of
/// those with limits one in four thousand.
#[test]
fn thin_limbs_under_a_heavy_trunk_do_not_glide() {
    const STARTS: usize = 6;
    for (name, kind) in kinds() {
        // How far each goes in the third and in the fourth second.
        let (mut third, mut fourth) = (Vec::new(), Vec::new());
        for shift in 0..STARTS {
            let mut world = world();
            floor(&mut world);
            let figures: Vec<_> = (0..FIGURES)
                .map(|number| figure_shifted(&mut world, number, shift, &kind, TIPS))
                .collect();
            let trunks = |world: &World| {
                let place = |id| world.body(id).expect("a body").centre;
                figures.iter().map(|f| place(f[0].0)).collect::<Vec<_>>()
            };
            steps(&mut world, 120);
            let mut before = trunks(&world);
            for went in [&mut third, &mut fourth] {
                steps(&mut world, 60);
                let now = trunks(&world);
                went.extend(before.iter().zip(&now).map(|(a, b)| a.distance(*b)));
                before = now;
            }
            for (number, at) in before.iter().enumerate() {
                let start = format!("shift {shift} {name} {number}");
                assert!(at.y > 0.0, "{start}: in the ground, {at:?}");
            }
        }
        let further = |went: &[f32], than: f32| went.iter().filter(|&&far| far > than).count();
        let all = third.len();
        println!(
            "{name}: over a millimetre {} and {} of {all}, over a centimetre {} and {}",
            further(&third, 0.001),
            further(&fourth, 0.001),
            further(&third, 0.01),
            further(&fourth, 0.01),
        );
        assert!(further(&third, 0.001) < all / 5, "{name}: third second");
        let (creep, fall) = if name == "ball" {
            (all / 10, 4)
        } else {
            (2, 1)
        };
        assert!(further(&fourth, 0.003) <= creep, "{name}: they creep");
        assert!(further(&fourth, 0.01) <= fall, "{name}: they glide");
    }
}

/// Joints of many figures are solved eight at once and those of one alone one by one, with the same bits,
/// also when limbs turn far.
#[test]
fn a_figure_whirls_the_same_alone_and_among_others() {
    const WHIRLS: Vec3 = Vec3::new(5.0, -20.0, 25.0);
    for kind in kinds().map(|(_, kind)| kind) {
        let mut many = world();
        let figures: Vec<_> = (0..FIGURES)
            .map(|number| figure(&mut many, number, &kind, WHIRLS))
            .collect();
        steps(&mut many, 60);
        for number in [2, 7, 15] {
            let mut one = world();
            let alone = figure(&mut one, number, &kind, WHIRLS);
            steps(&mut one, 60);
            for ((there, _), (here, _)) in figures[number].iter().zip(alone) {
                let (there, here) = (many.body(*there), one.body(here));
                let [a, b] = [there, here].map(|body| {
                    let body = body.expect("a body");
                    (body.pose, body.velocity, body.spin)
                });
                assert_eq!(a, b, "figure {number}");
            }
        }
    }
}
