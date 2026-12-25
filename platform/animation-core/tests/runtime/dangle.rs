//! Hair, tails and capes that swing by themselves.

use std::f64::consts::TAU;

use animation_core::dangle::{Around, Capsule, Dangles, Dangling};
use animation_core::graph_def::DangleDef;
use animation_core::math::{Mat4, Quat, Transform, Vec3};
use animation_core::skeleton::{Joint, Pose, Skeleton};

const STEP: f64 = 1.0 / 60.0;
const GRAVITY: Vec3 = Vec3::new(0.0, -9.81, 0.0);
/// The parts of the rope are this long.
const PART: f64 = 0.25;

fn joint(name: &str, parent: Option<usize>, t: [f64; 3], turn: Quat) -> Joint {
    Joint {
        name: name.into(),
        parent,
        rest: Transform {
            translation: Vec3::from_array(t),
            rotation: turn,
            scale: Vec3::ONE,
        },
        inverse_bind: Mat4::IDENTITY,
    }
}

/// Somebody with a rope of three parts that hangs straight down at the back, a feather that sticks
/// out to the side, and a hand that does not hang loose.
fn skeleton() -> Skeleton {
    // The joints are turned in their own ways.
    let turn = Quat::from_axis_angle(Vec3::new(1.0, 2.0, 3.0), 1.2);
    let down = turn.conjugate().rotate_vec3(Vec3::Y * -PART).to_array();
    Skeleton::new(vec![
        joint("body", None, [0.0, 1.5, 0.0], Quat::IDENTITY),
        joint("rope_1", Some(0), [0.0, 0.0, -0.2], turn),
        joint("rope_2", Some(1), down, Quat::IDENTITY),
        joint("rope_3", Some(2), down, Quat::IDENTITY),
        joint("end", Some(3), down, Quat::IDENTITY),
        joint("feather", Some(0), [0.1, 0.2, 0.0], Quat::IDENTITY),
        joint("tip", Some(5), [0.3, 0.0, 0.0], Quat::IDENTITY),
        joint("hand", Some(0), [-0.5, 0.0, 0.0], Quat::IDENTITY),
    ])
    .unwrap()
}

fn loose(joint: &str) -> DangleDef {
    DangleDef {
        joint: joint.to_owned(),
        hertz: 0.0,
        damping: 0.0,
        gravity: 1.0,
        air: 0.0,
        radius: 0.02,
    }
}

struct Case {
    skeleton: Skeleton,
    hangs: Dangling,
    body: Vec<Capsule>,
    before: Option<Mat4>,
    wind: Vec3,
}

impl Case {
    fn new(defs: &[DangleDef], body: &[Capsule]) -> Self {
        let skeleton = skeleton();
        let dangles = Dangles::new(&skeleton, defs).unwrap().unwrap();
        let hangs = Dangling::new(&dangles, &skeleton, |_| Mat4::IDENTITY, body).unwrap();
        Self {
            skeleton,
            hangs,
            body: body.to_vec(),
            before: None,
            wind: Vec3::ZERO,
        }
    }

    fn step(&mut self, place: Mat4) {
        let around = Around {
            place,
            before: self.before.replace(place).unwrap_or(place),
            gravity: GRAVITY,
            wind: self.wind,
            body: &self.body,
        };
        let pose = self.skeleton.rest_pose();
        let above = |_: usize| Mat4::IDENTITY;
        self.hangs
            .step(&self.skeleton, above, &pose, around, STEP)
            .unwrap();
    }

    fn pose(&self, part: f64) -> Pose {
        let mut pose = self.skeleton.rest_pose();
        let above = |_: usize| Mat4::IDENTITY;
        self.hangs
            .apply(&self.skeleton, above, &mut pose, part)
            .unwrap();
        pose
    }

    /// Where a joint is in the space of the figure.
    fn at(&self, joint: &str, part: f64) -> Vec3 {
        let pose = self.pose(part);
        let world = self.skeleton.compute_world_transforms(&pose).unwrap();
        world[self.skeleton.joint_index(joint).unwrap()].translation()
    }
}

fn place(at: Vec3, turn: Quat) -> Mat4 {
    Mat4::from_trs(at, turn, Vec3::ONE)
}

fn apart(a: Vec3, b: Vec3) -> f64 {
    (a - b).length()
}

#[test]
fn a_figure_that_stands_still_looks_as_it_was_made() {
    // A stiff rope and a feather that would sink if nothing held it.
    let stiff = |joint: &str| DangleDef {
        hertz: 1.5,
        damping: 0.3,
        ..loose(joint)
    };
    let mut case = Case::new(&[stiff("rope_1"), stiff("feather")], &[]);
    let there = place(
        Vec3::new(5.0, 2.0, 1.0),
        Quat::from_axis_angle(Vec3::Y, 2.0),
    );
    for _ in 0..180 {
        case.step(there);
    }
    let rest = case.skeleton.rest_pose();
    let rest = case.skeleton.compute_world_transforms(&rest).unwrap();
    for joint in ["rope_2", "rope_3", "end", "tip", "hand"] {
        let usual = rest[case.skeleton.joint_index(joint).unwrap()].translation();
        let now = case.at(joint, 1.0);
        assert!(apart(now, usual) < 1e-6, "{joint}: {now:?} {usual:?}");
    }
}

#[test]
fn a_loose_part_swings_like_a_pendulum() {
    let mut case = Case::new(&[loose("rope_3")], &[]);
    // It leans, so the last part of the rope hangs 8 degrees off to begin with.
    let lean = 8.0_f64.to_radians();
    let place = place(Vec3::ZERO, Quat::from_axis_angle(Vec3::Z, lean));
    let mut angles = Vec::new();
    for _ in 0..240 {
        case.step(place);
        let [from, to] = ["rope_3", "end"].map(|j| place.transform_point(case.at(j, 1.0)));
        assert!((apart(from, to) - PART).abs() < 1e-9);
        angles.push((to.x - from.x).atan2(from.y - to.y));
    }
    let crossed = angles.windows(2).enumerate();
    let crossed: Vec<f64> = crossed
        .filter(|(_, pair)| pair[0].signum() != pair[1].signum())
        .map(|(i, pair)| (i as f64 + pair[0] / (pair[0] - pair[1])) * STEP)
        .collect();
    let half = (crossed[crossed.len() - 1] - crossed[0]) / (crossed.len() - 1) as f64;
    let expected = TAU * (PART / 9.81).sqrt() * (1.0 + lean * lean / 16.0);
    let off = (2.0 * half / expected - 1.0).abs();
    assert!(off < 0.02, "{} s instead of {expected} s", 2.0 * half);
    // It does not gain anything by swinging.
    let most = |part: &[f64]| part.iter().fold(0.0, |most: f64, a| most.max(a.abs()));
    assert!(most(&angles[180..]) <= lean * 1.01);
    assert!(most(&angles[..60]) > lean * 0.9);
}

#[test]
fn it_lags_behind_blows_in_the_wind_and_comes_to_rest() {
    let rope = DangleDef {
        hertz: 0.0,
        air: 2.0,
        ..loose("rope_1")
    };
    let mut case = Case::new(&[rope], &[]);
    let usual = case.at("end", 1.0);
    let mut x = 0.0;
    for _ in 0..30 {
        x += 3.0 * STEP;
        case.step(place(Vec3::new(x, 0.0, 0.0), Quat::IDENTITY));
    }
    let behind = case.at("end", 1.0).x - usual.x;
    assert!(behind < -0.25, "{behind}");
    // A picture between two steps lies between them.
    let [before, now] = [0.0, 1.0].map(|part| case.at("rope_2", part));
    assert!(apart(case.at("rope_2", 0.5), (before + now) * 0.5) < 1e-3);

    // The wind pushes as much as 2 a second of its speed, and gravity pulls with 9.81.
    case.wind = Vec3::new(3.0, 0.0, 0.0);
    for _ in 0..900 {
        case.step(place(Vec3::new(x, 0.0, 0.0), Quat::IDENTITY));
    }
    let way = case.at("end", 1.0) - case.at("rope_1", 1.0);
    let (angle, expected) = (way.x.atan2(-way.y), (6.0_f64 / 9.81).atan());
    assert!((angle - expected).abs() < 0.01, "{angle} {expected}");

    // Somebody who is suddenly somewhere else does not drag it along.
    case.wind = Vec3::ZERO;
    case.step(place(Vec3::new(500.0, 0.0, 0.0), Quat::IDENTITY));
    assert!(apart(case.at("end", 0.0), case.at("end", 1.0)) < 1e-9);
    assert!(apart(case.at("end", 1.0), usual) < 0.02);
}

#[test]
fn it_slides_off_the_body() {
    // A leg behind which the rope hangs, and the back that it is fastened inside of.
    let leg = Capsule {
        ends: [Vec3::new(0.0, 1.2, 0.0), Vec3::new(0.0, 0.4, 0.0)],
        radius: 0.1,
    };
    let back = Capsule {
        ends: [Vec3::new(-0.2, 1.3, -0.2), Vec3::new(0.2, 1.3, -0.2)],
        radius: 0.3,
    };
    let mut case = Case::new(&[loose("rope_1")], &[leg, back]);
    // Leaning on the back it hangs away from the leg, and to the front it would go through it.
    let lean = |angle: f64| place(Vec3::ZERO, Quat::from_axis_angle(Vec3::X, angle));
    for i in 0..600 {
        let angle = (f64::from(i) * STEP * 2.0).sin() * 0.9;
        case.step(lean(angle));
        for joint in ["rope_2", "rope_3", "end"] {
            let at = case.at(joint, 1.0);
            let near = Vec3::new(0.0, at.y.clamp(0.4, 1.2), 0.0);
            assert!(
                apart(at, near) > 0.12 - 2e-3,
                "{joint} is in the leg: {at:?}"
            );
        }
    }
}

#[test]
fn what_cannot_hang_is_told() {
    let skeleton = skeleton();
    let told = |defs: &[DangleDef]| Dangles::new(&skeleton, defs).unwrap_err().to_string();
    assert!(told(&[loose("tail")]).contains("\"tail\" is not in the skeleton"));
    let twice = [loose("rope_1"), loose("rope_2")];
    assert!(told(&twice).contains("\"rope_2\" hangs loose already"));
    let wrong = DangleDef {
        hertz: -1.0,
        ..loose("rope_1")
    };
    assert!(told(&[wrong]).contains("needs a hertz of 0 or more"));
    assert!(Dangles::new(&skeleton, &[]).unwrap().is_none());
}

#[test]
fn what_something_else_moves_is_left_alone() {
    let mut case = Case::new(&[loose("rope_1")], &[]);
    let rope: Vec<usize> = (1..4).collect();
    let lean = place(Vec3::ZERO, Quat::from_axis_angle(Vec3::X, 0.6));
    let usual = case.at("end", 1.0);
    case.hangs.leave(rope);
    for _ in 0..60 {
        case.step(lean);
    }
    assert!(apart(case.at("end", 1.0), usual) < 1e-9);
    case.hangs.leave(Vec::new());
    for _ in 0..60 {
        case.step(lean);
    }
    assert!(apart(case.at("end", 1.0), usual) > 0.2);
}
