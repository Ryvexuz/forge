//! Feet of a figure on ground that is not level.

use std::sync::Arc;

use animation_core::feet::{Feet, Footing};
use animation_core::graph::AnimGraph;
use animation_core::graph_def::{FootDef, GraphDef};
use animation_core::math::{Mat4, Quat, Transform, Vec3};
use animation_core::skeleton::{Joint, Pose, Skeleton};

use crate::support::{clip, clip_def, clip_state, layer, machine};

const KNEE: usize = 3;
const FOOT: [usize; 2] = [4, 7];

/// Hips 0.92 m up with two legs of 0.45 m and 0.42 m, slightly bent to the front, which is z.
fn skeleton() -> Skeleton {
    let joint = |name: &str, parent: Option<usize>, t: [f64; 3]| Joint {
        name: name.into(),
        parent,
        rest: Transform {
            translation: Vec3::from_array(t),
            ..Transform::IDENTITY
        },
        inverse_bind: Mat4::IDENTITY,
    };
    let mut joints = vec![
        joint("root", None, [0.0; 3]),
        joint("hips", Some(0), [0.0, 0.92, 0.0]),
    ];
    for (side, x) in [("l", 0.1), ("r", -0.1)] {
        let first = joints.len();
        joints.push(joint(&format!("thigh_{side}"), Some(1), [x, -0.02, 0.0]));
        joints.push(joint(
            &format!("shin_{side}"),
            Some(first),
            [0.0, -0.44, 0.09],
        ));
        joints.push(joint(
            &format!("foot_{side}"),
            Some(first + 1),
            [0.0, -0.4, -0.12],
        ));
    }
    Skeleton::new(joints).unwrap()
}

fn graph(joints: &[(&str, f64)]) -> Result<Arc<AnimGraph>, String> {
    let foot = |(joint, reach): &(&str, f64)| FootDef {
        joint: (*joint).to_owned(),
        reach: *reach,
    };
    let def = GraphDef {
        clips: vec![clip_def("stand", true)],
        machines: vec![machine("main", vec![clip_state("stand")], Vec::new())],
        layers: vec![layer("base", "main")],
        feet: joints.iter().map(foot).collect(),
        ..GraphDef::default()
    };
    let clips = [clip("stand", 1.0, Vec::new())];
    AnimGraph::compile(&def, &skeleton(), &clips).map_err(|error| error.to_string())
}

fn feet() -> Feet {
    let graph = graph(&[("foot_l", 0.4), ("foot_r", 0.3)]).unwrap();
    graph.feet().unwrap().clone()
}

fn world(pose: &Pose) -> Vec<Mat4> {
    skeleton().compute_world_transforms(pose).unwrap()
}

fn on(ground: [Footing; 2]) -> Pose {
    let mut pose = skeleton().rest_pose();
    feet()
        .place(&skeleton(), Mat4::IDENTITY, &mut pose, &ground)
        .unwrap();
    pose
}

fn lift(lift: f64) -> Footing {
    Footing {
        lift,
        ..Footing::LEVEL
    }
}

#[test]
fn feet_go_up_and_down_with_the_ground_and_legs_keep_their_length() {
    let rest = world(&skeleton().rest_pose());
    for ground in [
        [0.2, 0.0],
        [0.0, -0.25],
        [0.15, -0.15],
        [0.1, 0.3],
        [-0.3, -0.3],
    ] {
        let pose = on(ground.map(lift));
        let now = world(&pose);
        for (side, foot) in FOOT.into_iter().enumerate() {
            let at = |of: &[Mat4], joint: usize| of[joint].translation();
            let off = at(&now, foot) - at(&rest, foot) - Vec3::new(0.0, ground[side], 0.0);
            assert!(off.length() < 1e-9, "{ground:?} foot {side}: {off:?}");
            let knee = foot - 1;
            for joint in [knee, foot] {
                let long = |of: &[Mat4]| (at(of, joint) - at(of, joint - 1)).length();
                assert!((long(&now) - long(&rest)).abs() < 1e-9);
            }
            // In front of the line from the hip to the foot, and not to a side.
            let middle = (at(&now, knee - 1) + at(&now, foot)) * 0.5;
            let front = at(&now, knee) - middle;
            assert!(
                front.z > 0.05 && front.x.abs() < 1e-9,
                "{ground:?}: {front:?}"
            );
            // The foot itself stays level.
            let toes = now[foot].to_rotation_quat().rotate_vec3(Vec3::Z);
            assert!((toes - Vec3::Z).length() < 1e-9, "{toes:?}");
        }
        let sunk = rest[1].translation().y - now[1].translation().y;
        let lowest = ground[0].min(ground[1]).min(0.0);
        assert!((sunk + lowest).abs() < 1e-9, "{ground:?}: {sunk}");
    }
}

#[test]
fn level_ground_leaves_a_pose_alone_and_far_ground_is_reached_for() {
    assert_eq!(on([Footing::LEVEL; 2]), skeleton().rest_pose());
    // Higher than a leg folds: it stops, and nothing breaks.
    let now = world(&on([lift(0.95), lift(0.0)]));
    assert!(now.iter().all(|at| at.translation().is_finite()));
    let rest = world(&skeleton().rest_pose());
    assert!((now[FOOT[1]].translation() - rest[FOOT[1]].translation()).length() < 1e-9);
}

#[test]
fn feet_lie_flat_on_a_slope() {
    let normal = Vec3::new(0.0, 0.9, -0.3).normalize();
    let ground = Footing { lift: 0.05, normal };
    let now = world(&on([ground, Footing::LEVEL]));
    let up = |joint: usize| now[joint].to_rotation_quat().rotate_vec3(Vec3::Y);
    assert!((up(FOOT[0]) - normal).length() < 1e-9);
    assert!((up(FOOT[1]) - Vec3::Y).length() < 1e-9);
}

/// Many tools write skeletons in centimetres with z up, below a node that makes up for it.
#[test]
fn skeletons_in_other_measures_stand_the_same() {
    let turn = Quat::from_axis_angle(Vec3::X, -std::f64::consts::FRAC_PI_2);
    let size = Vec3::new(0.01, 0.01, 0.01);
    let above = Mat4::from_trs(Vec3::ZERO, turn, size);
    let mut joints = skeleton().joints.clone();
    for joint in &mut joints {
        let to = turn.conjugate().rotate_vec3(joint.rest.translation) * 100.0;
        joint.rest.translation = to;
    }
    let turned = Skeleton::new(joints).unwrap();
    let feet = feet();
    let ground = [lift(0.2), lift(-0.1)];
    let mut pose = turned.rest_pose();
    let spots = feet.spots(&turned, above, &pose).unwrap();
    let plain = feet.spots(&skeleton(), Mat4::IDENTITY, &skeleton().rest_pose());
    for ((a, reach), (b, other)) in spots.iter().zip(plain.unwrap()) {
        assert!((*a - b).length() < 1e-9 && *reach == other);
    }
    feet.place(&turned, above, &mut pose, &ground).unwrap();
    let now = turned.compute_world_transforms(&pose).unwrap();
    let plain = world(&on(ground));
    for (joint, (a, b)) in now.iter().zip(&plain).enumerate() {
        let off = above.transform_point(a.translation()) - b.translation();
        assert!(off.length() < 1e-9, "joint {joint}: {off:?}");
    }
    assert!((now[KNEE].translation() - turned.rest_pose().locals[KNEE].translation).length() > 1.0);
}

#[test]
fn feet_that_cannot_stand_are_told() {
    for (joints, words) in [
        (vec![("toe", 0.4)], "\"toe\" is not in the skeleton"),
        (vec![("thigh_l", 0.4)], "\"thigh_l\" needs a knee"),
        (vec![("foot_l", 0.0)], "\"foot_l\" needs a reach"),
        (vec![("foot_l", 0.4), ("foot_l", 0.4)], "shares its leg"),
    ] {
        let error = graph(&joints).err().unwrap();
        assert!(error.contains(words), "{error}");
    }
    assert!(graph(&[]).unwrap().feet().is_none());
    let mut pose = skeleton().rest_pose();
    let one = feet().place(&skeleton(), Mat4::IDENTITY, &mut pose, &[Footing::LEVEL]);
    assert!(one.is_err());
}
