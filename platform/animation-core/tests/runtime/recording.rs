//! Clips in little memory.

use animation_core::clip::{SampledClip, TrackKeys};
use animation_core::graph_def::*;
use animation_core::math::{Quat, Vec3};
use animation_core::recording::pack_clips;

use crate::support::*;

const RATE: f64 = 30.0;
/// The library keeps within 0.1 mm, and single numbers round a little on top.
const NEAR: f64 = 0.000_12;

/// Somebody who goes ahead and waves with everything. A foot also goes up and down.
fn long(name: &str, seconds: f64) -> SampledClip {
    let times = || (0..=(seconds * RATE) as usize).map(|i| i as f64 / RATE);
    let turns = |axis: Vec3, own: f64| {
        let turn = |time: f64| {
            let angle = 0.7 * (time * own).sin() + 0.2 * (time * own * 2.7).cos();
            (time, Quat::from_axis_angle(axis, angle))
        };
        Some(TrackKeys::Linear(times().map(turn).collect()))
    };
    let way: Vec<_> = times()
        .map(|t| (t, [0.1 * t.sin(), 0.0, 1.3 * t]))
        .collect();
    let step = |time: f64| (time, [-0.1, 0.1 * (3.0 * time).sin().max(0.0), 0.0]);
    let step: Vec<_> = times().map(step).collect();
    let mut tracks = vec![
        translation("root", &way),
        translation("foot_l", &step),
        translation("hips", &step),
        translation("spine", &step),
        translation("arm", &step),
    ];
    tracks[1].rotation = turns(Vec3::X, 1.3);
    tracks[2].rotation = turns(Vec3::Y, 0.6);
    tracks[3].rotation = turns(Vec3::Z, 1.7);
    tracks[4].rotation = turns(Vec3::X, 2.4);
    clip(name, seconds, tracks)
}

fn packed(mut clip: SampledClip) -> SampledClip {
    let skeleton = skeleton();
    let all = skeleton.joints.len();
    pack_clips(std::slice::from_mut(&mut clip), &skeleton, all).unwrap();
    clip
}

#[test]
fn a_packed_clip_shows_the_same() {
    // More than one piece: these are a minute long.
    let raw = long("walk", 130.0);
    let small = packed(raw.clone());
    let recording = small.recording.as_ref().unwrap();
    // The way of the figure is still there, and the rest is not kept twice.
    assert_eq!(small.tracks, raw.tracks[..1]);
    let keys = 3901 * (4 * size_of::<(f64, Vec3)>() + 4 * size_of::<(f64, Quat)>());
    assert!(
        recording.size() * 10 < keys,
        "{} of {keys}",
        recording.size()
    );

    let skeleton = skeleton();
    let mut random = Random(3);
    let borders = [0.0, 59.99, 60.0, 60.01, 120.0, 130.0, 131.0, -1.0];
    for time in borders
        .into_iter()
        .chain((0..2000).map(|_| random.next() * 130.0))
    {
        let [a, b] = [&raw, &small].map(|clip| {
            let pose = clip.sample(&skeleton, time, false);
            skeleton.compute_world_transforms(&pose).unwrap()
        });
        for (joint, (a, b)) in a.iter().zip(&b).enumerate() {
            for near in [Vec3::ZERO, Vec3::X * 0.05, Vec3::Y * 0.05, Vec3::Z * 0.05] {
                let [a, b] = [a, b].map(|at| at.transform_point(near));
                assert!((a - b).length() < NEAR, "{joint} at {time}: {a:?} {b:?}");
            }
        }
    }
}

#[test]
fn a_figure_goes_and_moves_by_it_as_before() {
    let def = GraphDef {
        clips: vec![clip_def("walk", true)],
        machines: vec![machine("main", vec![clip_state("walk")], Vec::new())],
        layers: vec![layer("base", "main")],
        root_motion: root_motion(),
        ..GraphDef::default()
    };
    let raw = long("walk", 10.0);
    let mut before = Character::new(&def, std::slice::from_ref(&raw));
    let mut now = Character::new(&def, &[packed(raw)]);
    for _ in 0..1500 {
        before.step(1.0 / 60.0);
        now.step(1.0 / 60.0);
        assert_eq!(before.world, now.world);
        for joint in 0..6 {
            assert!((before.joint(joint) - now.joint(joint)).length() < NEAR);
        }
    }
}

#[test]
fn what_would_not_be_the_same_stays_as_it_is() {
    let same = |clip: SampledClip| {
        let small = packed(clip.clone());
        assert_eq!(small, clip);
        assert!(small.recording.is_none());
    };
    // Short ones, a few tracks, and those that jump from key to key.
    same(gait("walk", 1.0, 1.5, 0.5, 0.0));
    same(clip("one", 9.0, vec![long("one", 9.0).tracks.remove(4)]));
    let mut steps = long("steps", 9.0);
    for track in &mut steps.tracks {
        track.rotation = None;
        if let Some(TrackKeys::Linear(keys)) = track.translation.take() {
            track.translation = Some(TrackKeys::Step(keys));
        }
    }
    same(steps);

    // Keys at uneven times are kept, next to others that are packed.
    let mut mixed = long("mixed", 9.0);
    let Some(TrackKeys::Linear(keys)) = &mut mixed.tracks[4].rotation else {
        panic!("it has turns");
    };
    keys.remove(100);
    let uneven = mixed.tracks[4].rotation.clone();
    let small = packed(mixed);
    assert_eq!(small.tracks.len(), 2);
    assert_eq!(small.tracks[1].joint_name, "arm");
    assert_eq!(small.tracks[1].rotation, uneven);
    assert_eq!(small.tracks[1].translation, None);
    // Nothing is packed twice.
    assert_eq!(packed(small.clone()), small);
}
