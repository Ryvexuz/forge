//! Time per character for the animation runtime with many characters.
//!
//! Each of 1,000 characters on a 65 joint rig plays a base layer (idle and a
//! walk/run blend space in a state machine, with root motion and foot events)
//! and a masked upper body layer, and then builds its world joint matrices.
//!
//! Run with `--release`; options: `--characters N --frames N`.

use animation_core::animator::Animator;
use animation_core::clip::{SampledClip, SampledJointTrack, TrackKeys};
use animation_core::graph::AnimGraph;
use animation_core::graph_def::*;
use animation_core::math::{Mat4, Quat, Transform, Vec3};
use animation_core::skeleton::{Joint, Skeleton};
use animation_core::{AnimError, RootMotionDef};
use std::time::Instant;

const JOINTS: usize = 65;
/// Spine, arms and head hang below this joint.
const UPPER: usize = 9;
const FRAME: f64 = 1.0 / 60.0;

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

/// Every joint swings; the root travels `stride` per cycle.
fn clip(name: &str, duration: f64, stride: f64, swing: f64) -> SampledClip {
    let keys = 30;
    let at = |k: u32| duration * f64::from(k) / f64::from(keys);
    let mut tracks: Vec<SampledJointTrack> = (1..JOINTS)
        .map(|j| SampledJointTrack {
            joint_name: format!("j{j}"),
            translation: None,
            rotation: Some(TrackKeys::Linear(
                (0..=keys)
                    .map(|k| {
                        let turn = std::f64::consts::TAU * f64::from(k) / f64::from(keys);
                        let angle = swing * (turn + j as f64 * 0.4).sin();
                        (at(k), Quat::from_axis_angle(Vec3::X, angle))
                    })
                    .collect(),
            )),
            scale: None,
        })
        .collect();
    tracks.push(SampledJointTrack {
        joint_name: "j0".into(),
        translation: Some(TrackKeys::Linear(vec![
            (0.0, Vec3::ZERO),
            (duration, Vec3::new(0.0, 0.0, stride)),
        ])),
        rotation: None,
        scale: None,
    });
    SampledClip {
        name: name.into(),
        duration,
        tracks,
        recording: None,
    }
}

fn graph() -> GraphDef {
    let clip_def = |name: &str, feet: bool| {
        let duration = if name == "run" { 0.7 } else { 1.0 };
        let contacts = if feet {
            vec![
                NamedTime {
                    name: "left".into(),
                    time: 0.0,
                },
                NamedTime {
                    name: "right".into(),
                    time: duration / 2.0,
                },
            ]
        } else {
            Vec::new()
        };
        ClipDef {
            name: name.into(),
            file: None,
            clip: None,
            looping: true,
            mirror: false,
            events: contacts.clone(),
            sync_markers: contacts,
        }
    };
    let state = |name: &str, motion| StateDef {
        name: name.into(),
        motion,
        speed: 1.0,
        speed_param: None,
        at: None,
    };
    let transition = |from: &str, to: &str, op, blend| {
        let mut t = TransitionDef::new(Some(from), to);
        t.blend = blend;
        t.when.push(ConditionDef {
            param: "speed".into(),
            op,
            value: 0.3,
        });
        t
    };
    let sample = |clip: &str, at: f64| BlendSampleDef {
        clip: clip.into(),
        at: vec![at],
    };
    let layer = |name: &str, machine: &str| LayerDef {
        name: name.into(),
        machine: machine.into(),
        mode: LayerMode::Override,
        weight: 1.0,
        weight_param: None,
        mask: Vec::new(),
    };
    let mut upper = layer("upper", "upper");
    upper.weight = 0.8;
    upper.mask.push(MaskDef {
        joint: format!("j{UPPER}"),
        weight: 1.0,
        descendants: true,
    });
    GraphDef {
        parameters: vec![ParameterDef {
            name: "speed".into(),
            kind: ParameterKind::Float {
                default: 0.0,
                smoothing_hz: Some(3.0),
            },
        }],
        clips: vec![
            clip_def("idle", false),
            clip_def("walk", true),
            clip_def("run", true),
            clip_def("wave", false),
        ],
        blend_spaces: vec![BlendSpaceDef {
            name: "gait".into(),
            axes: vec!["speed".into()],
            samples: vec![sample("walk", 1.5), sample("run", 4.0)],
        }],
        machines: vec![
            MachineDef {
                name: "main".into(),
                entry: "idle".into(),
                states: vec![
                    state("idle", MotionDef::Clip("idle".into())),
                    state("move", MotionDef::BlendSpace("gait".into())),
                ],
                transitions: vec![
                    transition(
                        "idle",
                        "move",
                        CompareOp::Greater,
                        TransitionBlend::CrossFade,
                    ),
                    transition(
                        "move",
                        "idle",
                        CompareOp::LessEqual,
                        TransitionBlend::Inertial,
                    ),
                ],
            },
            MachineDef {
                name: "upper".into(),
                entry: "wave".into(),
                states: vec![state("wave", MotionDef::Clip("wave".into()))],
                transitions: Vec::new(),
            },
        ],
        layers: vec![layer("base", "main"), upper],
        root_motion: Some(RootMotionDef {
            joint: "j0".into(),
            vertical: false,
            rotation: true,
        }),
        feet: Vec::new(),
        searches: Vec::new(),
        warps: Vec::new(),
        dangle: Vec::new(),
        joints: Default::default(),
        sides: Default::default(),
    }
}

fn option(name: &str, default: usize) -> Result<usize, String> {
    let args: Vec<String> = std::env::args().collect();
    match args.iter().position(|a| a == name) {
        Some(i) => args
            .get(i + 1)
            .and_then(|v| v.parse().ok())
            .filter(|&v| v > 0)
            .ok_or_else(|| format!("{name} needs a positive number")),
        None => Ok(default),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let characters = option("--characters", 1000)?;
    let frames = option("--frames", 600)?;
    let skeleton = skeleton()?;
    let clips = [
        clip("idle", 1.0, 0.0, 0.05),
        clip("walk", 1.0, 1.5, 0.3),
        clip("run", 0.7, 2.8, 0.5),
        clip("wave", 1.0, 0.0, 0.2),
    ];
    let graph = AnimGraph::compile(&graph(), &skeleton, &clips)?;
    let speed = graph.param("speed").ok_or("no speed parameter")?;
    let mut crowd: Vec<Animator> = (0..characters)
        .map(|_| Animator::new(graph.clone()))
        .collect();
    let mut matrices = Vec::with_capacity(JOINTS);
    // Each character speeds up and slows down on its own beat, so at any time
    // some are idle, walking, running or between them.
    let drive = |frame: usize, i: usize| {
        let beat = (frame + i * 7) % 480;
        f64::from((beat / 60) as u32).min(4.0) * f64::from(u8::from(beat < 360))
    };
    let mut update_time = 0.0;
    let mut matrix_time = 0.0;
    let mut worst_frame = 0.0f64;
    let (mut travelled, mut events) = (0.0, 0usize);
    let warm_up = 480;
    for frame in 0..warm_up + frames {
        let started = Instant::now();
        for (i, animator) in crowd.iter_mut().enumerate() {
            animator.set_float(speed, drive(frame, i))?;
            animator.update(FRAME)?;
        }
        let updated = started.elapsed().as_secs_f64();
        for animator in &crowd {
            skeleton.world_transforms_into(animator.pose(), &mut matrices)?;
            std::hint::black_box(&matrices);
        }
        let done = started.elapsed().as_secs_f64();
        if frame >= warm_up {
            update_time += updated;
            matrix_time += done - updated;
            worst_frame = worst_frame.max(done);
            for animator in &crowd {
                travelled += animator.root_motion().translation.z;
                events += animator.events().len();
            }
        }
    }
    let per = |total: f64| total * 1e6 / (frames * characters) as f64;
    println!("animation_bench: characters={characters} joints={JOINTS} frames={frames}");
    println!("  update          {:.3} us per character", per(update_time));
    println!("  world matrices  {:.3} us per character", per(matrix_time));
    println!(
        "  frame           {:.3} ms mean, {:.3} ms worst (one thread)",
        (update_time + matrix_time) * 1e3 / frames as f64,
        worst_frame * 1e3
    );
    println!(
        "  events={events} mean_travel_m={:.3}",
        travelled / characters as f64
    );
    Ok(())
}
