//! A small rig whose clips have known feet, root and events.

use animation_core::animator::Animator;
use animation_core::clip::{SampledClip, SampledJointTrack, TrackKeys};
use animation_core::graph::AnimGraph;
use animation_core::graph_def::*;
use animation_core::math::{Mat4, Quat, Transform, Vec3};
use animation_core::skeleton::{Joint, Skeleton};
use animation_core::{RootMotion, RootMotionDef, rotate_yaw};
use std::sync::Arc;

pub const ROOT: usize = 0;
pub const HIPS: usize = 1;
pub const FOOT_L: usize = 2;
pub const SPINE: usize = 4;
pub const ARM: usize = 5;

/// Feet hang straight off the root, so a foot's blended position is the blend
/// of the clips' positions and can be worked out by hand.
pub fn skeleton() -> Skeleton {
    let joint = |name: &str, parent: Option<usize>, t: [f64; 3]| Joint {
        name: name.into(),
        parent,
        rest: Transform {
            translation: Vec3::new(t[0], t[1], t[2]),
            ..Transform::IDENTITY
        },
        inverse_bind: Mat4::IDENTITY,
    };
    Skeleton::new(vec![
        joint("root", None, [0.0, 0.0, 0.0]),
        joint("hips", Some(0), [0.0, 1.0, 0.0]),
        joint("foot_l", Some(0), [-0.1, 0.0, 0.0]),
        joint("foot_r", Some(0), [0.1, 0.0, 0.0]),
        joint("spine", Some(1), [0.0, 0.3, 0.0]),
        joint("arm", Some(4), [0.2, 0.0, 0.0]),
    ])
    .unwrap()
}

pub fn translation(joint: &str, keys: &[(f64, [f64; 3])]) -> SampledJointTrack {
    SampledJointTrack {
        joint_name: joint.into(),
        translation: Some(TrackKeys::Linear(
            keys.iter()
                .map(|&(t, v)| (t, Vec3::new(v[0], v[1], v[2])))
                .collect(),
        )),
        rotation: None,
        scale: None,
    }
}

/// Rotation about +Z in degrees.
pub fn roll(joint: &str, keys: &[(f64, f64)]) -> SampledJointTrack {
    SampledJointTrack {
        joint_name: joint.into(),
        translation: None,
        rotation: Some(TrackKeys::Linear(
            keys.iter()
                .map(|&(t, deg)| (t, Quat::from_axis_angle(Vec3::Z, deg.to_radians())))
                .collect(),
        )),
        scale: None,
    }
}

pub fn clip(name: &str, duration: f64, tracks: Vec<SampledJointTrack>) -> SampledClip {
    SampledClip {
        name: name.into(),
        duration,
        tracks,
        recording: None,
    }
}

/// A walk or run cycle. The root moves `stride` metres per cycle at constant
/// speed. Each foot is planted for `duty` of the cycle, the left from
/// `offset` and the right half a cycle later, and while planted it moves back
/// under the root exactly as fast as the root moves forward.
pub fn gait(name: &str, duration: f64, stride: f64, duty: f64, offset: f64) -> SampledClip {
    let foot = |joint: &str, x: f64, down: f64| {
        let mut at = vec![
            0.0,
            1.0,
            down.rem_euclid(1.0),
            (down + duty).rem_euclid(1.0),
        ];
        at.sort_by(f64::total_cmp);
        at.dedup_by(|a, b| (*a - *b).abs() < 1e-12);
        let keys: Vec<(f64, [f64; 3])> = at
            .iter()
            .map(|&u| {
                let since = (u - down).rem_euclid(1.0);
                let reach = stride * duty / 2.0;
                let z = if since <= duty {
                    reach - stride * since
                } else {
                    -reach + 2.0 * reach * (since - duty) / (1.0 - duty)
                };
                (u * duration, [x, 0.0, z])
            })
            .collect();
        translation(joint, &keys)
    };
    clip(
        name,
        duration,
        vec![
            translation(
                "root",
                &[(0.0, [0.0, 0.0, 0.0]), (duration, [0.0, 0.0, stride])],
            ),
            foot("foot_l", -0.1, offset),
            foot("foot_r", 0.1, offset + 0.5),
        ],
    )
}

pub fn named(list: &[(&str, f64)]) -> Vec<NamedTime> {
    list.iter()
        .map(|&(name, time)| NamedTime {
            name: name.into(),
            time,
        })
        .collect()
}

pub fn clip_def(name: &str, looping: bool) -> ClipDef {
    ClipDef {
        name: name.into(),
        file: None,
        clip: None,
        looping,
        mirror: false,
        events: Vec::new(),
        sync_markers: Vec::new(),
    }
}

pub fn float(name: &str, default: f64) -> ParameterDef {
    ParameterDef {
        name: name.into(),
        kind: ParameterKind::Float {
            default,
            smoothing_hz: None,
        },
    }
}

pub fn trigger(name: &str) -> ParameterDef {
    ParameterDef {
        name: name.into(),
        kind: ParameterKind::Trigger,
    }
}

pub fn state(name: &str, motion: MotionDef) -> StateDef {
    StateDef {
        name: name.into(),
        motion,
        speed: 1.0,
        speed_param: None,
        at: None,
    }
}

pub fn clip_state(name: &str) -> StateDef {
    state(name, MotionDef::Clip(name.into()))
}

pub fn when(mut t: TransitionDef, param: &str, op: CompareOp, value: f64) -> TransitionDef {
    t.when.push(ConditionDef {
        param: param.into(),
        op,
        value,
    });
    t
}

pub fn on(t: TransitionDef, trigger: &str) -> TransitionDef {
    when(t, trigger, CompareOp::Triggered, 0.0)
}

pub fn machine(name: &str, states: Vec<StateDef>, transitions: Vec<TransitionDef>) -> MachineDef {
    MachineDef {
        name: name.into(),
        entry: states[0].name.clone(),
        states,
        transitions,
    }
}

pub fn layer(name: &str, machine: &str) -> LayerDef {
    LayerDef {
        name: name.into(),
        machine: machine.into(),
        mode: LayerMode::Override,
        weight: 1.0,
        weight_param: None,
        mask: Vec::new(),
    }
}

pub fn root_motion() -> Option<RootMotionDef> {
    Some(RootMotionDef {
        joint: "root".into(),
        vertical: false,
        rotation: true,
    })
}

pub const WALK_TIME: f64 = 1.0;
pub const WALK_STRIDE: f64 = 1.5;
pub const RUN_TIME: f64 = 0.7;
pub const RUN_STRIDE: f64 = 2.8;
/// Blend space positions of the walk and run samples.
pub const WALK_AT: f64 = 1.5;
pub const RUN_AT: f64 = 4.0;

/// Clips and data of a `speed`-driven walk/run blend space. Events are at the
/// foot contacts; `markers` also uses the contacts to keep the clips in step.
pub fn locomotion(
    walk: (f64, f64),
    run: (f64, f64),
    markers: bool,
) -> (GraphDef, Vec<SampledClip>) {
    let contacts = |duration: f64, offset: f64| {
        named(&[
            ("left", offset * duration),
            ("right", (offset + 0.5).rem_euclid(1.0) * duration),
        ])
    };
    let mut clips = Vec::new();
    let mut defs = Vec::new();
    for (name, duration, stride, (duty, offset)) in [
        ("walk", WALK_TIME, WALK_STRIDE, walk),
        ("run", RUN_TIME, RUN_STRIDE, run),
    ] {
        clips.push(gait(name, duration, stride, duty, offset));
        let mut def = clip_def(name, true);
        def.events = contacts(duration, offset);
        if markers {
            def.sync_markers = contacts(duration, offset);
        }
        defs.push(def);
    }
    let sample = |clip: &str, at: f64| BlendSampleDef {
        clip: clip.into(),
        at: vec![at],
    };
    let def = GraphDef {
        parameters: vec![float("speed", WALK_AT)],
        clips: defs,
        blend_spaces: vec![BlendSpaceDef {
            name: "gait".into(),
            axes: vec!["speed".into()],
            samples: vec![sample("walk", WALK_AT), sample("run", RUN_AT)],
        }],
        machines: vec![machine(
            "main",
            vec![state("move", MotionDef::BlendSpace("gait".into()))],
            Vec::new(),
        )],
        layers: vec![layer("base", "main")],
        root_motion: root_motion(),
        ..GraphDef::default()
    };
    (def, clips)
}

/// An animator and the character's accumulated placement.
pub struct Character {
    pub animator: Animator,
    pub skeleton: Skeleton,
    pub world: RootMotion,
}

impl Character {
    pub fn new(def: &GraphDef, clips: &[SampledClip]) -> Self {
        let skeleton = skeleton();
        let graph: Arc<AnimGraph> = AnimGraph::compile(def, &skeleton, clips).unwrap();
        Self {
            animator: Animator::new(graph),
            skeleton,
            world: RootMotion::ZERO,
        }
    }

    pub fn step(&mut self, dt: f64) {
        self.animator.update(dt).unwrap();
        self.world = self.world.then(self.animator.root_motion());
    }

    pub fn set(&mut self, name: &str, value: f64) {
        let id = self.animator.graph().param(name).unwrap();
        self.animator.set_float(id, value).unwrap();
    }

    pub fn fire(&mut self, name: &str) {
        let id = self.animator.graph().param(name).unwrap();
        self.animator.set_trigger(id).unwrap();
    }

    pub fn local(&self, joint: usize) -> Transform {
        self.animator.pose().locals[joint]
    }

    /// Where a joint is in the world.
    pub fn joint(&self, joint: usize) -> Vec3 {
        let pose = self.animator.pose();
        let local = self.skeleton.compute_world_transforms(pose).unwrap()[joint].translation();
        self.world.translation + rotate_yaw(self.world.yaw, local)
    }

    /// Names of the events of the last step, in order.
    pub fn events(&self) -> Vec<String> {
        self.animator
            .events()
            .iter()
            .map(|e| self.animator.graph().event_name(e.name).to_owned())
            .collect()
    }
}

pub fn close(a: f64, b: f64, tolerance: f64) {
    assert!(
        (a - b).abs() <= tolerance,
        "{a} is not within {tolerance} of {b}"
    );
}

/// Deterministic pseudo-random values in `[0, 1)`.
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}
