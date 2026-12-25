//! What it takes to find movement in an hour of recordings (motion matching).
//!
//! 200 characters on a 65 joint rig each go their own way for ten seconds. Every 0.1 s each looks
//! through all the moments of the hour for the one that fits best. This is measured against the same
//! characters looking every 0.2 s.
//!
//! Run with `--release`; options: `--minutes N --characters N --raw`, the last to leave
//! the clips as they are.

use animation_core::animator::Animator;
use animation_core::clip::{SampledClip, SampledJointTrack, TrackKeys};
use animation_core::graph::AnimGraph;
use animation_core::graph_def::*;
use animation_core::math::{Mat4, Quat, Transform, Vec3};
use animation_core::recording::{Recording, pack_clips};
use animation_core::skeleton::{Joint, Skeleton};
use animation_core::{AnimError, RootMotionDef, rotate_yaw};
use std::sync::Arc;
use std::time::{Duration, Instant};

const JOINTS: usize = 65;
const STEP: f64 = 1.0 / 60.0;

struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005);
        self.0 = self.0.wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as f64 / f64::from(1_u32 << 31)
    }
}

fn skeleton() -> Result<Skeleton, AnimError> {
    let joints = (0..JOINTS)
        .map(|i| Joint {
            name: format!("j{i}"),
            // Chains of eight hanging off the root.
            parent: (i > 0).then(|| if i % 8 == 1 { 0 } else { i - 1 }),
            rest: Transform {
                translation: Vec3::new(0.0, 0.12, 0.0),
                ..Transform::IDENTITY
            },
            inverse_bind: Mat4::IDENTITY,
        })
        .collect();
    Skeleton::new(joints)
}

/// A minute of somebody who wanders about, with 30 keys in a second.
fn minute(name: &str, dice: &mut Dice) -> SampledClip {
    let count = 60 * 30;
    let (mut at, mut yaw, mut speed, mut spin) = (Vec3::ZERO, 0.0, 1.0_f64, 0.0);
    let (mut fast, mut round, mut phase) = (1.0, 0.0, 0.0);
    let (mut places, mut turns) = (Vec::new(), Vec::new());
    let mut joints = vec![Vec::new(); JOINTS - 1];
    for i in 0..=count {
        let time = f64::from(i) / 30.0;
        if i % 45 == 0 {
            (fast, round) = (dice.roll() * 4.0, dice.roll() * 3.0 - 1.5);
        }
        places.push((time, at));
        turns.push((time, Quat::from_axis_angle(Vec3::Y, yaw)));
        for (joint, keys) in joints.iter_mut().enumerate() {
            let swing = 0.2 * speed.min(2.0) * (phase + joint as f64 * 0.4).sin();
            keys.push((time, Quat::from_axis_angle(Vec3::X, swing)));
        }
        speed += (fast - speed) * 0.15;
        spin += (round - spin) * 0.15;
        phase += (0.9 + 0.2 * speed) * std::f64::consts::TAU / 30.0;
        yaw += spin / 30.0;
        at += rotate_yaw(yaw, Vec3::Z) * (speed / 30.0);
    }
    let track = |joint: usize, places, turns| SampledJointTrack {
        joint_name: format!("j{joint}"),
        translation: places,
        rotation: Some(TrackKeys::Linear(turns)),
        scale: None,
    };
    let mut tracks = vec![track(0, Some(TrackKeys::Linear(places)), turns)];
    let joints = joints.into_iter().enumerate();
    tracks.extend(joints.map(|(joint, keys)| track(joint + 1, None, keys)));
    SampledClip {
        name: name.to_owned(),
        duration: 60.0,
        tracks,
        recording: None,
    }
}

fn takes(minutes: usize) -> Vec<SampledClip> {
    let mut dice = Dice(4);
    let minute = |i| minute(&format!("take {i}"), &mut dice);
    (0..minutes).map(minute).collect()
}

fn graph(clips: &[SampledClip], every: f64, mirrored: bool) -> Result<Arc<AnimGraph>, AnimError> {
    let mut search = SearchDef::new("move", ["x", "z"]);
    search.clips = clips.iter().map(|clip| clip.name.clone()).collect();
    search.joints = vec!["j8".into(), "j16".into()];
    search.turn = Some("turn".into());
    search.every = every;
    search.mirrored = mirrored;
    let float = |name: &str| ParameterDef {
        name: name.into(),
        kind: ParameterKind::Float {
            default: 0.0,
            smoothing_hz: None,
        },
    };
    let clip_def = |clip: &SampledClip| ClipDef {
        name: clip.name.clone(),
        file: None,
        clip: None,
        looping: false,
        mirror: false,
        events: Vec::new(),
        sync_markers: Vec::new(),
    };
    let def = GraphDef {
        parameters: ["x", "z", "turn"].map(float).into(),
        clips: clips.iter().map(clip_def).collect(),
        searches: vec![search],
        machines: vec![MachineDef {
            name: "main".into(),
            entry: "move".into(),
            states: vec![StateDef {
                name: "move".into(),
                motion: MotionDef::Search("move".into()),
                speed: 1.0,
                speed_param: None,
                at: None,
            }],
            transitions: Vec::new(),
        }],
        layers: vec![LayerDef {
            name: "base".into(),
            machine: "main".into(),
            mode: LayerMode::Override,
            weight: 1.0,
            weight_param: None,
            mask: Vec::new(),
        }],
        root_motion: Some(RootMotionDef {
            joint: "j0".into(),
            vertical: false,
            rotation: true,
        }),
        // Nothing here has another side, and what is in the middle is as much work.
        sides: [("j0".to_owned(), "j0".to_owned())].into(),
        ..GraphDef::default()
    };
    AnimGraph::compile(&def, &skeleton()?, clips)
}

/// The time of one step of one character.
fn measure(graph: &Arc<AnimGraph>, characters: usize) -> Result<Duration, AnimError> {
    let mut dice = Dice(9);
    let mut all: Vec<Animator> = (0..characters)
        .map(|_| Animator::new(graph.clone()))
        .collect();
    let ids = ["x", "z", "turn"].map(|name| graph.param(name));
    let steps = 600;
    let mut spent = Duration::ZERO;
    for step in 0..steps {
        for animator in &mut all {
            if step % 60 == 0 {
                let wish = [
                    dice.roll() * 2.0 - 1.0,
                    dice.roll() * 4.0,
                    dice.roll() * 120.0 - 60.0,
                ];
                for (id, value) in ids.into_iter().flatten().zip(wish) {
                    animator.set_float(id, value)?;
                }
            }
        }
        let start = Instant::now();
        for animator in &mut all {
            animator.update(STEP)?;
        }
        spent += start.elapsed();
    }
    Ok(spent / (steps * characters) as u32)
}

fn main() -> Result<(), AnimError> {
    let args: Vec<String> = std::env::args().collect();
    let option = |name: &str, usual: usize| {
        let at = args.iter().position(|arg| arg == name);
        let value = at.and_then(|at| args.get(at + 1)?.parse().ok());
        value.unwrap_or(usual)
    };
    let (minutes, characters) = (option("--minutes", 60), option("--characters", 200));
    let mut clips = takes(minutes);
    if !args.iter().any(|arg| arg == "--raw") {
        // A key is a time and four numbers.
        let before = minutes * 1801 * (JOINTS - 1) * size_of::<(f64, Quat)>();
        let start = Instant::now();
        let skeleton = skeleton()?;
        pack_clips(&mut clips, &skeleton, JOINTS)?;
        let took = start.elapsed();
        let packed = clips.iter().filter_map(|clip| clip.recording.as_ref());
        let after: usize = packed.map(Recording::size).sum();
        println!(
            "{:.1} MB packed to {:.1} MB in {took:.1?}",
            before as f64 / 1e6,
            after as f64 / 1e6
        );
    }
    let mirrored = args.iter().any(|arg| arg == "--mirrored");
    let start = Instant::now();
    let often = graph(&clips, 0.1, mirrored)?;
    println!("{minutes} minutes made ready in {:.1?}", start.elapsed());
    let often = measure(&often, characters)?;
    let seldom = measure(&graph(&clips, 0.2, mirrored)?, characters)?;
    println!("a step of a character: {often:.2?}, looking half as often {seldom:.2?}");
    // One step in 6 looks, or one in 12.
    println!("a look: {:.1?}", often.saturating_sub(seldom) * 12);
    Ok(())
}
