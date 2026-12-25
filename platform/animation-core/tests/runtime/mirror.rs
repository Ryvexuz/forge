//! Clips with left and right exchanged, against what a mirror shows.

use std::collections::BTreeMap;
use std::sync::Arc;

use animation_core::RootMotion;
use animation_core::animator::Animator;
use animation_core::clip::{SampledClip, SampledJointTrack, TrackKeys};
use animation_core::graph::AnimGraph;
use animation_core::graph_def::*;
use animation_core::math::{Mat4, Quat, Transform, Vec3};
use animation_core::skeleton::{Joint, Skeleton};

use crate::support::*;

struct Dice(u64);

impl Dice {
    /// From -1 to 1.
    fn roll(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005);
        self.0 = self.0.wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as f64 / f64::from(1_u32 << 30) - 1.0
    }

    fn vector(&mut self, size: f64) -> Vec3 {
        Vec3::new(self.roll(), self.roll(), self.roll()) * size
    }

    fn turn(&mut self, most: f64) -> Quat {
        let axis = self.vector(1.0) + Vec3::new(0.0, 1e-3, 0.0);
        Quat::from_axis_angle(axis * (1.0 / axis.length()), self.roll() * most)
    }
}

/// Which way is left.
#[derive(Clone, Copy)]
enum Left {
    X,
    Z,
}

impl Left {
    /// Turns what is meant for `X`.
    fn place(self, v: Vec3) -> Vec3 {
        match self {
            Self::X => v,
            Self::Z => Vec3::new(-v.z, v.y, v.x),
        }
    }

    fn mirror(self, v: Vec3) -> Vec3 {
        match self {
            Self::X => Vec3::new(-v.x, v.y, v.z),
            Self::Z => Vec3::new(v.x, v.y, -v.z),
        }
    }
}

/// Every joint: what it hangs on, where it rests in the figure and its other side.
const JOINTS: [(&str, Option<usize>, [f64; 3], usize); 9] = [
    ("root", None, [0.0, 0.0, 0.0], 0),
    ("hips", Some(0), [0.0, 1.0, 0.02], 1),
    ("thigh_l", Some(1), [0.1, 0.9, 0.0], 5),
    ("shin_l", Some(2), [0.12, 0.5, 0.03], 6),
    ("spine", Some(1), [0.0, 1.3, -0.03], 4),
    ("thigh_r", Some(1), [-0.1, 0.9, 0.0], 2),
    ("shin_r", Some(5), [-0.12, 0.5, 0.03], 3),
    ("hand_l", Some(4), [0.6, 1.2, 0.1], 8),
    ("hand_r", Some(4), [-0.6, 1.2, 0.1], 7),
];

/// A figure whose joints have their axes anywhere, those of the left other than those of the right.
fn figure(left: Left, dice: &mut Dice) -> Skeleton {
    let mut turns: Vec<Quat> = Vec::new();
    let joints = JOINTS.map(|(name, parent, at, _)| {
        let turn = match parent {
            Some(_) => dice.turn(3.0),
            None => Quat::IDENTITY,
        };
        turns.push(turn);
        let (above, from) = parent.map_or((Quat::IDENTITY, Vec3::ZERO), |p| {
            (turns[p], Vec3::from_array(JOINTS[p].2))
        });
        let off = left.place(Vec3::from_array(at) - from);
        Joint {
            name: name.into(),
            parent,
            rest: Transform {
                translation: above.conjugate().rotate_vec3(off),
                rotation: above.conjugate() * turn,
                scale: Vec3::ONE,
            },
            inverse_bind: Mat4::IDENTITY,
        }
    });
    Skeleton::new(joints.into()).unwrap()
}

/// Everything moves and turns.
fn wild(skeleton: &Skeleton, dice: &mut Dice) -> SampledClip {
    let mut yaw = 0.0;
    let tracks = skeleton.joints.iter().map(|joint| {
        let times = (0..=20).map(|i| f64::from(i) * 0.1);
        let keys = times.map(|time| {
            let root = joint.parent.is_none();
            yaw += dice.roll() * 0.5;
            let turn = if root {
                Quat::from_axis_angle(Vec3::Y, yaw)
            } else {
                joint.rest.rotation * dice.turn(0.8)
            };
            let place = joint.rest.translation + dice.vector(if root { 1.0 } else { 0.05 });
            ((time, place), (time, turn))
        });
        let (places, turns) = keys.unzip();
        SampledJointTrack {
            joint_name: joint.name.clone(),
            translation: Some(TrackKeys::Linear(places)),
            rotation: Some(TrackKeys::Linear(turns)),
            scale: None,
        }
    });
    let tracks = tracks.collect();
    clip("wild", 2.0, tracks)
}

fn graph(change: impl FnOnce(&mut GraphDef)) -> GraphDef {
    let mut def = GraphDef {
        clips: vec![clip_def("wild", false)],
        machines: vec![machine("main", vec![clip_state("wild")], Vec::new())],
        layers: vec![layer("base", "main")],
        root_motion: root_motion(),
        ..GraphDef::default()
    };
    change(&mut def);
    def
}

/// Where the character and its joints get to, step by step.
fn plays(graph: &Arc<AnimGraph>, skeleton: &Skeleton) -> Vec<(RootMotion, Vec<Mat4>)> {
    let mut animator = Animator::new(graph.clone());
    let mut place = RootMotion::ZERO;
    let steps = (0..115).map(|_| {
        animator.update(1.0 / 60.0).unwrap();
        place = place.then(animator.root_motion());
        let joints = skeleton.compute_world_transforms(animator.pose()).unwrap();
        (place, joints)
    });
    steps.collect()
}

fn near(a: Vec3, b: Vec3, what: &str) {
    assert!((a - b).length() < 1e-5, "{what}: {a:?} and {b:?}");
}

#[test]
fn a_mirrored_clip_is_what_a_mirror_shows() {
    for (seed, left) in [(3, Left::X), (4, Left::Z)] {
        let dice = &mut Dice(seed);
        let skeleton = figure(left, dice);
        let clips = [wild(&skeleton, dice)];
        let compile = |def| AnimGraph::compile(&def, &skeleton, &clips).unwrap();
        let seen = plays(&compile(graph(|_| {})), &skeleton);
        let mirrored = plays(&compile(graph(|def| def.clips[0].mirror = true)), &skeleton);
        // Points beside a joint tell how it is turned. Its own axes are other ones on the other side.
        let rest = skeleton.compute_world_transforms(&skeleton.rest_pose());
        let rest = rest.unwrap();
        let beside = |joint: usize, joints: &[Mat4], point: Vec3| {
            let back = rest[joint].inverse().unwrap();
            joints[joint].transform_point(back.transform_point(point))
        };
        let mut far: f64 = 0.0;
        for ((place, joints), (other_place, others)) in seen.iter().zip(&mirrored) {
            near(
                left.mirror(place.translation),
                other_place.translation,
                "the way",
            );
            close(-place.yaw, other_place.yaw, 1e-6);
            far = far.max(place.yaw.abs());
            for (joint, (name, .., other)) in JOINTS.into_iter().enumerate() {
                for off in [Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::Z] {
                    let point = rest[joint].translation() + off;
                    let there = beside(joint, joints, point);
                    let here = beside(other, others, left.mirror(point));
                    near(left.mirror(there), here, name);
                }
            }
        }
        assert!(far > 0.5, "it hardly turns: {far}");
    }
}

/// What has no other side.
fn with(skeleton: &Skeleton, name: &str, parent: &str) -> Skeleton {
    let mut joints = skeleton.joints.clone();
    joints.push(Joint {
        name: name.into(),
        parent: skeleton.joint_index(parent),
        rest: Transform {
            translation: Vec3::new(0.0, 0.2, 0.1),
            ..Transform::IDENTITY
        },
        inverse_bind: Mat4::IDENTITY,
    });
    Skeleton::new(joints).unwrap()
}

#[test]
fn a_sword_stays_in_its_hand_and_a_face_smiles_on_the_other_side() {
    let dice = &mut Dice(9);
    let mut skeleton = with(&figure(Left::X, dice), "sword", "hand_r");
    for shape in ["shape smileLeft", "shape smileRight"] {
        skeleton = with(&skeleton, shape, "spine");
        skeleton.joints.last_mut().unwrap().rest = Transform::IDENTITY;
    }
    let mut wild = wild(&skeleton, dice);
    let turned = dice.turn(1.0);
    for track in &mut wild.tracks {
        match track.joint_name.as_str() {
            "sword" => track.rotation = Some(TrackKeys::Step(vec![(0.0, turned)])),
            "shape smileLeft" => {
                *track = translation("shape smileLeft", &[(0.0, [0.7, 0.0, 0.0])]);
            }
            "shape smileRight" => {
                *track = translation("shape smileRight", &[(0.0, [0.1, 0.0, 0.0])]);
            }
            _ => {}
        }
    }
    let clips = [wild];
    let def = graph(|def| def.clips[0].mirror = true);
    let mut animator = Animator::new(AnimGraph::compile(&def, &skeleton, &clips).unwrap());
    animator.update(0.25).unwrap();
    let there = clips[0].sample(&skeleton, 0.25, false);
    let here = &animator.pose().locals;
    let [sword, left, right] = [9, 10, 11];
    near(
        here[sword].translation,
        there.locals[sword].translation,
        "sword",
    );
    assert!(here[sword].rotation.angle_between(turned) < 1e-6);
    close(here[left].translation.x, 0.1, 1e-6);
    close(here[right].translation.x, 0.7, 1e-6);
}

#[test]
fn sides_that_names_do_not_tell_are_said() {
    let dice = &mut Dice(5);
    let named = figure(Left::X, dice);
    let clips = [wild(&named, dice)];
    let mut skeleton = named.clone();
    let mut other = clips.clone();
    for (old, new) in [
        ("thigh_l", "bone 7"),
        ("thigh_r", "bone 3"),
        ("shin_l", "bone 8"),
        ("shin_r", "bone 4"),
        ("hand_l", "bone 9"),
        ("hand_r", "bone 5"),
    ] {
        let joint = skeleton.joint_index(old).unwrap();
        skeleton.joints[joint].name = new.into();
        other[0].tracks[joint].joint_name = new.into();
    }
    let sides = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        let owned = |(a, b): &(&str, &str)| (a.to_string(), b.to_string());
        pairs.iter().map(owned).collect()
    };
    let mirrored = |pairs: &[(&str, &str)]| {
        let def = graph(|def| {
            def.clips[0].mirror = true;
            def.sides = sides(pairs);
        });
        AnimGraph::compile(&def, &skeleton, &other).map_err(|e| e.to_string())
    };
    let told = mirrored(&[
        ("bone 7", "bone 3"),
        ("bone 4", "bone 8"),
        ("bone 9", "bone 5"),
    ]);
    let told = plays(&told.unwrap(), &skeleton);
    let def = graph(|def| def.clips[0].mirror = true);
    let known = plays(&AnimGraph::compile(&def, &named, &clips).unwrap(), &named);
    for ((_, told), (_, known)) in told.iter().zip(&known) {
        for (told, known) in told.iter().zip(known) {
            near(told.translation(), known.translation(), "told");
        }
    }
    for (pairs, wanted) in [
        (&[][..], "\"sides\" has to say"),
        (&[("bone 7", "x")], "unknown joint \"x\""),
        (
            &[("bone 7", "bone 3"), ("bone 4", "bone 3")],
            "\"bone 3\" is in two pairs",
        ),
        (
            &[("bone 8", "bone 4")],
            "what \"bone 8\" and \"bone 4\" hang on is not left and right",
        ),
        (&[("root", "hips")], "sides: what"),
    ] {
        let error = mirrored(pairs).unwrap_err();
        assert!(error.contains(wanted), "{error} does not say {wanted}");
    }
}

/// Somebody who only ever walks to the left.
fn to_the_left() -> (GraphDef, SampledClip) {
    let times = || (0..=240).map(|i| f64::from(i) / 60.0);
    let mut root = translation("root", &[]);
    // A circle of 2 m, in 8 s.
    let angle = |time: f64| time * std::f64::consts::TAU / 8.0;
    root.translation = Some(TrackKeys::Linear(
        times()
            .map(|t| {
                let (sin, cos) = angle(t).sin_cos();
                (t, Vec3::new(2.0 * (1.0 - cos), 0.0, 2.0 * sin))
            })
            .collect(),
    ));
    root.rotation = Some(TrackKeys::Linear(
        times()
            .map(|t| (t, Quat::from_axis_angle(Vec3::Y, angle(t))))
            .collect(),
    ));
    let mut search = SearchDef::new("move", ["x", "z"]);
    search.clips = vec!["left".into()];
    search.joints = vec!["foot_l".into(), "foot_r".into()];
    search.turn = Some("turn".into());
    search.steer = 0.0;
    let def = GraphDef {
        parameters: vec![float("x", 0.0), float("z", 1.5), float("turn", 0.0)],
        clips: vec![ClipDef {
            events: (0..19)
                .map(|i| NamedTime {
                    name: ["down_l", "breath", "down_r"][i % 3].into(),
                    time: 0.2 * (i + 1) as f64,
                })
                .collect(),
            ..clip_def("left", false)
        }],
        searches: vec![search],
        machines: vec![machine(
            "main",
            vec![state("move", MotionDef::Search("move".into()))],
            Vec::new(),
        )],
        layers: vec![layer("base", "main")],
        root_motion: root_motion(),
        ..GraphDef::default()
    };
    (def, clip("left", 4.0, vec![root]))
}

#[test]
fn a_search_finds_the_other_side_of_what_is_recorded() {
    let (mut def, clip) = to_the_left();
    let mut ends = Vec::new();
    for mirrored in [false, true] {
        def.searches[0].mirrored = mirrored;
        let graph = AnimGraph::compile(&def, &skeleton(), std::slice::from_ref(&clip)).unwrap();
        for to in [1.0, -1.0] {
            let mut animator = Animator::new(graph.clone());
            for (name, value) in [("x", 0.9 * to), ("turn", 45.0 * to)] {
                let id = graph.param(name).unwrap();
                animator.set_float(id, value).unwrap();
            }
            let mut place = RootMotion::ZERO;
            let mut heard = Vec::new();
            for _ in 0..90 {
                animator.update(1.0 / 60.0).unwrap();
                place = place.then(animator.root_motion());
                let events = animator.events().iter();
                heard.extend(events.map(|event| graph.event_name(event.name).to_owned()));
            }
            let playing = animator.playing("main").unwrap().0.to_owned();
            ends.push((place.yaw, playing, heard));
        }
    }
    let [left, not, also_left, right] = &ends[..] else {
        unreachable!()
    };
    assert!(left.0 > 0.9 && also_left.0 > 0.9, "{ends:?}");
    assert!(not.0 > 0.9, "nothing recorded goes there: {not:?}");
    assert!(right.0 < -0.9, "{right:?}");
    assert_eq!(also_left.1, "left");
    assert_eq!(right.1, "left (mirrored)");
    close(right.0, -also_left.0, 1e-6);
    let swapped = |name: &String| match name.as_str() {
        "down_l" => "down_r".to_owned(),
        "down_r" => "down_l".to_owned(),
        _ => name.clone(),
    };
    assert!(!also_left.2.is_empty(), "no events");
    let expected: Vec<String> = also_left.2.iter().map(swapped).collect();
    assert_eq!(right.2, expected);
}
