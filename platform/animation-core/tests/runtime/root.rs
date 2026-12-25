use crate::support::*;
use animation_core::RootMotionDef;
use animation_core::animator::Animator;
use animation_core::clip::{SampledClip, SampledJointTrack, TrackKeys};
use animation_core::graph::AnimGraph;
use animation_core::graph_def::*;
use animation_core::math::{Mat4, Transform};
use animation_core::math::{Quat, Vec3};
use animation_core::skeleton::{Joint, Skeleton};
use animation_core::{RootMotion, rotate_yaw};
use std::f64::consts::{FRAC_PI_2, TAU};

#[test]
fn travel_equals_the_clips_over_many_loops_and_any_step() {
    let (def, clips) = locomotion((0.5, 0.0), (0.5, 0.0), false);
    let mut c = Character::new(&def, &clips);
    let mut random = Random(5);
    let mut time = 0.0;
    while time < 200.0 {
        let dt = (random.next() * 0.09).min(200.0 - time);
        c.step(dt);
        time += dt;
    }
    close(c.world.translation.z, 200.0 * WALK_STRIDE, 0.001);
    close(c.world.translation.x, 0.0, 1e-9);
    // One step of a thousand cycles and a quarter.
    c.step(1000.25);
    close(c.world.translation.z, 1200.25 * WALK_STRIDE, 0.001);
    // The pose itself does not travel.
    close(c.local(ROOT).translation.z, 0.0, 1e-12);
}

#[test]
fn a_blend_travels_the_blended_distance() {
    let (def, clips) = locomotion((0.5, 0.0), (0.5, 0.0), false);
    let mut c = Character::new(&def, &clips);
    c.set("speed", 2.75);
    let cycle = (WALK_TIME + RUN_TIME) / 2.0;
    for _ in 0..50 * 17 {
        c.step(cycle / 17.0);
    }
    close(
        c.world.translation.z,
        50.0 * (WALK_STRIDE + RUN_STRIDE) / 2.0,
        0.001,
    );
}

#[test]
fn a_cross_fade_travels_the_weighted_speed() {
    let (mut def, clips) = locomotion((0.5, 0.0), (0.5, 0.0), false);
    let mut fade = on(TransitionDef::new(Some("walk"), "run"), "go");
    fade.duration = 0.5;
    fade.ease = EaseDef::Linear;
    def.parameters.push(trigger("go"));
    def.blend_spaces.clear();
    def.machines = vec![machine(
        "main",
        vec![clip_state("walk"), clip_state("run")],
        vec![fade],
    )];
    let mut c = Character::new(&def, &clips);
    c.fire("go");
    let dt = 0.5 / 32.0;
    for _ in 0..32 {
        c.step(dt);
    }
    let (walk, run) = (WALK_STRIDE / WALK_TIME, RUN_STRIDE / RUN_TIME);
    // Weights 1/32, 2/32 ... 1 average 33/64.
    close(
        c.world.translation.z,
        0.5 * (walk + (run - walk) * 33.0 / 64.0),
        1e-9,
    );
}

/// A clip that walks a quarter circle of radius 2 to the right, starting at
/// an arbitrary place and heading.
fn turning(name: &str, keys: u32, turn: f64, start: RootMotion) -> SampledClip {
    let mut translation = Vec::new();
    let mut rotation = Vec::new();
    for k in 0..=keys {
        let t = f64::from(k) / f64::from(keys);
        let angle = turn * t;
        let local = Vec3::new(2.0 * (1.0 - angle.cos()), 0.0, 2.0 * angle.sin());
        let place = start.then(RootMotion {
            translation: local,
            yaw: angle,
        });
        translation.push((t, place.translation));
        rotation.push((t, Quat::from_axis_angle(Vec3::Y, place.yaw)));
    }
    clip(
        name,
        1.0,
        vec![SampledJointTrack {
            joint_name: "root".into(),
            translation: Some(TrackKeys::Linear(translation)),
            rotation: Some(TrackKeys::Linear(rotation)),
            scale: None,
        }],
    )
}

fn play(source: SampledClip) -> Character {
    let def = GraphDef {
        clips: vec![clip_def(&source.name, true)],
        machines: vec![machine("main", vec![clip_state(&source.name)], Vec::new())],
        layers: vec![layer("base", "main")],
        root_motion: root_motion(),
        ..GraphDef::default()
    };
    Character::new(&def, &[source])
}

#[test]
fn turning_loops_add_up_to_a_circle() {
    let start = RootMotion {
        translation: Vec3::new(5.0, 0.0, -7.0),
        yaw: 2.5,
    };
    let mut c = play(turning("turn", 90, FRAC_PI_2, start));
    let at = |c: &Character, x: f64, z: f64, yaw: f64| {
        close(c.world.translation.x, x, 0.001);
        close(c.world.translation.z, z, 0.001);
        close(c.world.yaw, yaw, 1e-9);
    };
    let quarter = |c: &mut Character| {
        for _ in 0..90 {
            c.step(1.0 / 90.0);
        }
    };
    quarter(&mut c);
    at(&c, 2.0, 2.0, FRAC_PI_2);
    quarter(&mut c);
    at(&c, 4.0, 0.0, 2.0 * FRAC_PI_2);
    quarter(&mut c);
    at(&c, 2.0, -2.0, 3.0 * FRAC_PI_2);
    quarter(&mut c);
    at(&c, 0.0, 0.0, TAU);
    // Heading and place stay out of the pose.
    close(c.local(ROOT).translation.length(), 0.0, 1e-9);
    close(
        c.local(ROOT).rotation.angle_between(Quat::IDENTITY),
        0.0,
        1e-6,
    );
    // Ninety-seven more quarters in one step end a quarter past a whole circle.
    c.step(97.0);
    at(&c, 2.0, 2.0, 101.0 * FRAC_PI_2);
}

#[test]
fn a_whole_turn_in_one_cycle_is_not_lost() {
    let mut c = play(turning("spin", 16, TAU, RootMotion::ZERO));
    c.step(3.0);
    close(c.world.yaw, 3.0 * TAU, 1e-9);
    close(c.world.translation.length(), 0.0, 1e-9);
}

#[test]
fn vertical_root_motion_leaves_the_joint_at_its_rest_height() {
    // A root joint resting 0.9 m up, climbing 0.3 m while walking 1 m.
    let skeleton = Skeleton::new(vec![Joint {
        name: "root".into(),
        parent: None,
        rest: Transform {
            translation: Vec3::new(0.0, 0.9, 0.0),
            ..Transform::IDENTITY
        },
        inverse_bind: Mat4::IDENTITY,
    }])
    .unwrap();
    let climb = clip(
        "climb",
        1.0,
        vec![translation(
            "root",
            &[(0.0, [0.0, 0.9, 0.0]), (1.0, [0.0, 1.2, 1.0])],
        )],
    );
    for vertical in [false, true] {
        let def = GraphDef {
            clips: vec![clip_def("climb", true)],
            machines: vec![machine("main", vec![clip_state("climb")], Vec::new())],
            layers: vec![layer("base", "main")],
            root_motion: Some(RootMotionDef {
                joint: "root".into(),
                vertical,
                rotation: true,
            }),
            joints: Default::default(),
            ..GraphDef::default()
        };
        let graph = AnimGraph::compile(&def, &skeleton, std::slice::from_ref(&climb)).unwrap();
        let mut animator = Animator::new(graph);
        let mut world = RootMotion::ZERO;
        for _ in 0..20 {
            animator.update(0.125).unwrap();
            world = world.then(animator.root_motion());
        }
        // Two and a half cycles.
        close(world.translation.z, 2.5, 1e-9);
        let height = animator.pose().locals[0].translation.y;
        if vertical {
            close(world.translation.y, 2.5 * 0.3, 1e-9);
            close(height, 0.9, 1e-12);
        } else {
            close(world.translation.y, 0.0, 1e-12);
            close(height, 0.9 + 0.5 * 0.3, 1e-12);
        }
    }
}

#[test]
fn root_motion_composes_in_the_characters_frame() {
    let quarter = RootMotion {
        translation: Vec3::new(0.0, 0.0, 1.0),
        yaw: FRAC_PI_2,
    };
    // Forward, turn right, forward: one along Z, then one along X.
    let two = quarter.then(quarter);
    close(two.translation.x, 1.0, 1e-12);
    close(two.translation.z, 1.0, 1e-12);
    let back = two.then(two.inverse());
    close(back.translation.length() + back.yaw.abs(), 0.0, 1e-12);
    let z = rotate_yaw(FRAC_PI_2, Vec3::new(0.0, 0.0, 1.0));
    close(z.x, 1.0, 1e-12);
}
