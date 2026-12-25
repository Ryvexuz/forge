//! Heads that look at things and hands that reach for them.

use animation_core::aim::{Aim, Reach, Way};
use animation_core::math::{Mat4, Quat, Transform, Vec3};
use animation_core::skeleton::{Joint, Pose, Skeleton};

const TRUNK: [usize; 3] = [1, 2, 3];
const SHOULDER: usize = 5;
const HAND: usize = 7;
/// Its skeleton is in centimetres and lies on its back, as many files have it.
const SIZE: f64 = 0.01;

/// Somebody 1.6 m tall whose joints are turned in their own ways, with one arm of 0.3 m and 0.25 m
/// that hangs to the side with a bent elbow.
fn skeleton() -> Skeleton {
    let joint = |name: &str, parent: Option<usize>, t: [f64; 3], turn: (Vec3, f64)| Joint {
        name: name.into(),
        parent,
        rest: Transform {
            translation: Vec3::from_array(t) * (1.0 / SIZE),
            rotation: Quat::from_axis_angle(turn.0, turn.1),
            scale: Vec3::ONE,
        },
        inverse_bind: Mat4::IDENTITY,
    };
    let none = (Vec3::X, 0.0);
    Skeleton::new(vec![
        joint("hips", None, [0.0, 0.0, 1.0], none),
        joint("spine", Some(0), [0.0, 0.0, 0.2], (Vec3::Z, 0.7)),
        joint("neck", Some(1), [0.0, 0.0, 0.3], (Vec3::X, -0.4)),
        joint("head", Some(2), [0.0, 0.0, 0.1], (Vec3::Y, 0.3)),
        joint("collar", Some(1), [0.0, 0.0, 0.25], (Vec3::Z, -0.7)),
        joint("upper_arm", Some(4), [0.2, 0.0, 0.0], (Vec3::Y, 0.5)),
        joint("lower_arm", Some(5), [0.29, 0.05, 0.0], none),
        joint("hand", Some(6), [0.25, 0.0, 0.0], (Vec3::X, 1.0)),
    ])
    .unwrap()
}

/// Takes the lying skeleton upright, facing z.
fn above() -> Mat4 {
    let up = Quat::from_axis_angle(Vec3::X, -std::f64::consts::FRAC_PI_2);
    Mat4::from_trs(Vec3::ZERO, up, Vec3::ONE * SIZE)
}

fn world(pose: &Pose) -> Vec<Mat4> {
    let all = skeleton().compute_world_transforms(pose).unwrap();
    all.into_iter().map(|at| above().mul_mat(at)).collect()
}

fn way_to(pose: &Pose, joint: usize, point: Vec3) -> Way {
    Way::to(point - world(pose)[joint].translation(), 0.0).unwrap()
}

/// What was in front of a joint at rest and what was above it, now.
fn face(pose: &Pose, joint: usize) -> [Vec3; 2] {
    let rest = world(&skeleton().rest_pose())[joint].to_rotation_quat();
    let turn = world(pose)[joint].to_rotation_quat() * rest.conjugate();
    [Vec3::Z, Vec3::Y].map(|v| turn.rotate_vec3(v))
}

fn apart(a: Vec3, b: Vec3) -> f64 {
    (a - b).length()
}

#[test]
fn a_head_looks_at_a_place_and_stays_upright() {
    let skeleton = skeleton();
    let aim = Aim::new(&skeleton, above(), &TRUNK, Vec3::Z).unwrap();
    for point in [
        Vec3::new(3.0, 0.4, 2.0),
        Vec3::new(-2.0, 2.5, 0.5),
        Vec3::new(1.0, 1.6, -0.3),
    ] {
        let mut pose = skeleton.rest_pose();
        // The head moves with the trunk, so the way there is another one after each turn.
        for _ in 0..20 {
            let way = way_to(&pose, TRUNK[2], point);
            aim.turn(&skeleton, above(), &mut pose, way, 1.0).unwrap();
        }
        let head = world(&pose)[TRUNK[2]].translation();
        let [front, up] = face(&pose, TRUNK[2]);
        let to = (point - head).normalize();
        assert!(apart(front, to) < 1e-6, "{front:?} is not {to:?}");
        // The ears are level: what is to its side has the height of the head.
        let side = front.cross(up);
        assert!(side.y.abs() < 1e-6, "it leans by {}", side.y);
        assert!(up.y > 0.0);
        // Nothing gets longer or comes off.
        for joint in 1..skeleton.joints.len() {
            let before = skeleton.joints[joint].rest.translation;
            assert_eq!(pose.locals[joint].translation, before);
        }
    }
}

#[test]
fn joints_share_a_turn() {
    let skeleton = skeleton();
    let aim = Aim::new(&skeleton, above(), &TRUNK, Vec3::Z).unwrap();
    let mut pose = skeleton.rest_pose();
    let way = Way { left: 0.9, up: 0.0 };
    aim.turn(&skeleton, above(), &mut pose, way, 1.0).unwrap();
    for (joint, angle) in [(1, 0.3), (2, 0.6), (3, 0.9)] {
        let front = face(&pose, joint)[0];
        let to = Vec3::new(f64::sin(angle), 0.0, f64::cos(angle));
        assert!(apart(front, to) < 1e-9, "{joint}: {front:?}");
    }
    let (_, now) = aim.points(&skeleton, above(), &pose).unwrap();
    assert!((now.left - 0.9).abs() < 1e-9 && now.up.abs() < 1e-9);

    let mut half = skeleton.rest_pose();
    aim.turn(&skeleton, above(), &mut half, way, 0.5).unwrap();
    let (_, now) = aim.points(&skeleton, above(), &half).unwrap();
    assert!((now.left - 0.45).abs() < 1e-9);
}

#[test]
fn ways_go_round_by_the_short_side_and_stop_at_a_limit() {
    let to = |x: f64, y: f64, z: f64| Way::to(Vec3::new(x, y, z), 0.25).unwrap();
    let (left, right) = (to(0.1, 0.0, -1.0), to(-0.1, 0.0, -1.0));
    assert!((left.since(right).left + 2.0 * 0.1_f64.atan()).abs() < 1e-9);
    assert_eq!(to(0.0, 2.0, 0.0).left, 0.25);
    assert!((to(0.0, 2.0, 0.0).up - std::f64::consts::FRAC_PI_2).abs() < 1e-9);
    let far = Way {
        left: -2.0,
        up: 1.2,
    }
    .within(1.0);
    assert_eq!(
        far,
        Way {
            left: -1.0,
            up: 1.0
        }
    );
    assert_eq!(Way::to(Vec3::ZERO, 0.0), None);
}

#[test]
fn joints_that_aim_hang_on_each_other() {
    let skeleton = skeleton();
    let error = |joints: &[usize]| {
        let aim = Aim::new(&skeleton, above(), joints, Vec3::Z);
        aim.unwrap_err().to_string()
    };
    assert!(error(&[2, 7]).contains("`hand` does not hang on `neck`"));
    assert!(error(&[3, 2]).contains("`neck` does not hang on `head`"));
    assert!(error(&[2, 2]).contains("`neck` does not hang on `neck`"));
    assert!(error(&[]).contains("needs a joint"));
    // Joints between them may be left out.
    Aim::new(&skeleton, above(), &[1, HAND], Vec3::X).unwrap();
}

#[test]
fn a_hand_goes_to_a_handle_and_holds_it_as_it_is_turned() {
    let skeleton = skeleton();
    let reach = Reach::new(&skeleton, HAND, Vec3::Z * -1.0).unwrap();
    let handle = Vec3::new(0.3, 1.2, 0.35);
    let turn = Quat::from_axis_angle(Vec3::new(1.0, 2.0, 0.5), 1.1);
    let mut pose = skeleton.rest_pose();
    let start = reach.spot(&skeleton, above(), &pose).unwrap();
    let told = (handle, Some((turn, 1.0)));
    reach
        .place(&skeleton, above(), &mut pose, told, 1.0)
        .unwrap();
    let all = world(&pose);
    assert!(apart(all[HAND].translation(), handle) < 1e-9);
    assert!(all[HAND].to_rotation_quat().angle_between(turn) < 1e-6);
    // The rest of the figure has not moved, and the arm is as long as before.
    let rest = world(&skeleton.rest_pose());
    for joint in 0..=SHOULDER {
        assert!(apart(all[joint].translation(), rest[joint].translation()) < 1e-9);
    }
    let long = |all: &[Mat4]| apart(all[6].translation(), all[HAND].translation());
    assert!((long(&all) - long(&rest)).abs() < 1e-9);

    // Half of the way is on the line there.
    let mut half = skeleton.rest_pose();
    reach
        .place(&skeleton, above(), &mut half, told, 0.5)
        .unwrap();
    let spot = reach.spot(&skeleton, above(), &half).unwrap();
    assert!(apart(spot, (start + handle) * 0.5) < 1e-9);

    // What is too far away is pointed at with an arm that is all but straight.
    let far = Vec3::new(5.0, 1.45, 2.0);
    let mut pose = skeleton.rest_pose();
    let told = (far, None);
    reach
        .place(&skeleton, above(), &mut pose, told, 1.0)
        .unwrap();
    let all = world(&pose);
    let shoulder = all[SHOULDER].translation();
    let arm = all[HAND].translation() - shoulder;
    let most = 0.29_f64.hypot(0.05) + 0.25;
    assert!(
        arm.length() > 0.99 * most && arm.length() <= most,
        "{}",
        arm.length()
    );
    let to = (far - shoulder).normalize();
    assert!(apart(arm.normalize(), to) < 1e-9);

    let error = Reach::new(&skeleton, 1, Vec3::Z).unwrap_err().to_string();
    assert!(error.contains("`spine` cannot reach"), "{error}");
}
