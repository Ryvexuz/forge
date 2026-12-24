use crate::support::*;
use animation_core::math::{Mat4, Quat, Transform, Vec3};
use animation_core::retarget::Retargeter;
use animation_core::skeleton::{Joint, Pose, Skeleton};
use std::f64::consts::FRAC_PI_2;

fn joint(name: &str, parent: Option<usize>, t: [f64; 3], rotation: Quat) -> Joint {
    Joint {
        name: name.into(),
        parent,
        rest: Transform {
            translation: Vec3::new(t[0], t[1], t[2]),
            rotation,
            scale: Vec3::ONE,
        },
        inverse_bind: Mat4::IDENTITY,
    }
}

/// Hips 1 m up, an arm reaching 1 m along X.
fn small() -> Skeleton {
    let none = Quat::IDENTITY;
    Skeleton::new(vec![
        joint("hips", None, [0.0, 1.0, 0.0], none),
        joint("arm", Some(0), [0.0, 0.5, 0.0], none),
        joint("fore", Some(1), [1.0, 0.0, 0.0], none),
    ])
    .unwrap()
}

/// Twice the size, with the arm's own axes turned a quarter about Y, so that
/// its local +Z is the model's +X. It also has a hand the source lacks.
fn large() -> Skeleton {
    let none = Quat::IDENTITY;
    let turned = Quat::from_axis_angle(Vec3::Y, FRAC_PI_2);
    Skeleton::new(vec![
        joint("pelvis", None, [0.0, 2.0, 0.0], none),
        joint("upper", Some(0), [0.0, 1.0, 0.0], turned),
        joint("lower", Some(1), [0.0, 0.0, 2.0], none),
        joint("hand", Some(2), [0.0, 0.0, 0.5], none),
    ])
    .unwrap()
}

fn positions(skeleton: &Skeleton, pose: &Pose) -> Vec<Vec3> {
    skeleton
        .compute_world_transforms(pose)
        .unwrap()
        .into_iter()
        .map(Mat4::translation)
        .collect()
}

fn expect(actual: &[Vec3], wanted: &[[f64; 3]]) {
    assert_eq!(actual.len(), wanted.len());
    for (a, w) in actual.iter().zip(wanted) {
        let off = (*a - Vec3::new(w[0], w[1], w[2])).length();
        assert!(off < 1e-9, "{a:?} is not {w:?}");
    }
}

#[test]
fn angles_carry_over_and_proportions_stay_the_targets() {
    let (source, target) = (small(), large());
    let mut retargeter = Retargeter::new(
        &source,
        &target,
        &[("hips", "pelvis"), ("arm", "upper"), ("fore", "lower")],
        Some(("hips", "pelvis")),
    )
    .unwrap();
    close(retargeter.scale(), 2.0, 1e-12);
    let mut out = target.rest_pose();
    retargeter.apply(&source.rest_pose(), &mut out).unwrap();
    expect(
        &positions(&target, &out),
        &[
            [0.0, 2.0, 0.0],
            [0.0, 3.0, 0.0],
            [2.0, 3.0, 0.0],
            [2.5, 3.0, 0.0],
        ],
    );
    // Raise the source arm straight up and move its hips.
    let mut pose = source.rest_pose();
    pose.locals[0].translation = Vec3::new(0.1, 0.8, 0.3);
    pose.locals[1].rotation = Quat::from_axis_angle(Vec3::Z, FRAC_PI_2);
    retargeter.apply(&pose, &mut out).unwrap();
    expect(
        &positions(&target, &out),
        &[
            [0.2, 1.6, 0.6],
            [0.2, 2.6, 0.6],
            [0.2, 4.6, 0.6],
            [0.2, 5.1, 0.6],
        ],
    );
}

#[test]
fn a_skeleton_retargets_onto_itself_unchanged() {
    let skeleton = large();
    let pairs = ["pelvis", "upper", "lower", "hand"].map(|n| (n, n));
    let mut retargeter =
        Retargeter::new(&skeleton, &skeleton, &pairs, Some(("pelvis", "pelvis"))).unwrap();
    let mut pose = skeleton.rest_pose();
    pose.locals[0].translation = Vec3::new(1.0, 2.5, -1.0);
    for (i, local) in pose.locals.iter_mut().enumerate() {
        let axis = Vec3::new(1.0, i as f64, 0.5);
        local.rotation = Quat::from_axis_angle(axis, 0.3 * (i as f64 + 1.0)) * local.rotation;
    }
    let mut out = skeleton.rest_pose();
    retargeter.apply(&pose, &mut out).unwrap();
    for (a, b) in out.locals.iter().zip(&pose.locals) {
        assert!((a.translation - b.translation).length() < 1e-12);
        assert!(a.rotation.angle_between(b.rotation) < 1e-6);
    }
}

#[test]
fn unknown_and_doubled_joints_are_refused() {
    let (source, target) = (small(), large());
    let refused = |pairs: &[(&str, &str)], wanted: &str| {
        let message = Retargeter::new(&source, &target, pairs, None)
            .unwrap_err()
            .to_string();
        assert!(message.contains(wanted), "{message}");
    };
    refused(&[("tail", "upper")], "source skeleton has no joint 'tail'");
    refused(&[("arm", "tail")], "target skeleton has no joint 'tail'");
    refused(&[("arm", "upper"), ("fore", "upper")], "mapped twice");
}
