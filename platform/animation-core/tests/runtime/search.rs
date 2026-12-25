//! Motion matching: a figure that finds its movement in one long recording.

use std::f64::consts::TAU;
use std::sync::Arc;

use animation_core::RootMotion;
use animation_core::animator::Animator;
use animation_core::clip::{SampledClip, TrackKeys};
use animation_core::graph::AnimGraph;
use animation_core::graph_def::*;
use animation_core::math::Vec3;
use animation_core::rotate_yaw;

use crate::support::*;

const STEP: f64 = 1.0 / 60.0;
/// How long a foot is on the ground, as a part of two steps.
const DUTY: f64 = 0.6;

/// Numbers that look random, from 0 to 1.
struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005);
        self.0 = self.0.wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as f64 / f64::from(1_u32 << 31)
    }
}

/// A foot of the actor, in the world.
#[derive(Clone, Copy)]
struct Foot {
    side: f64,
    at: Vec3,
    /// Where it left the ground.
    left: Vec3,
    down: bool,
}

/// An actor who walks about, runs, turns and stands for some minutes, as on a stage where movement is
/// recorded. Their feet stay where they step.
fn session(name: &str, seconds: f64, dice: &mut Dice) -> SampledClip {
    let foot = |side: f64| Foot {
        side,
        at: Vec3::new(side, 0.0, 0.0),
        left: Vec3::ZERO,
        down: true,
    };
    let mut feet = [foot(-0.1), foot(0.1)];
    let (mut place, mut velocity, mut spin) = (RootMotion::ZERO, 0.0_f64, 0.0_f64);
    let (mut fast, mut round) = (0.0, 0.0);
    let (mut phase, mut until) = (0.3, 0.0);
    let mut keys = [Vec::new(), Vec::new(), Vec::new()];
    let mut turns = Vec::new();
    for i in 0..=(seconds / STEP) as usize {
        let time = i as f64 * STEP;
        keys[0].push((time, place.translation.to_array()));
        turns.push((time, place.rotation()));
        for (foot, keys) in feet.iter().zip(&mut keys[1..]) {
            let own = rotate_yaw(-place.yaw, foot.at - place.translation);
            keys.push((time, own.to_array()));
        }
        if time >= until {
            // Something else to do for a while.
            fast = [0.0, 1.4, 1.4, 3.0][(dice.roll() * 4.0) as usize];
            round = if fast > 0.0 {
                [0.0, 0.0, 1.6, -1.6][(dice.roll() * 4.0) as usize]
            } else {
                0.0
            };
            until = time + 1.0 + 1.5 * dice.roll();
        }
        velocity += (fast - velocity) * STEP * 5.0;
        spin += (round - spin) * STEP * 6.0;
        let ahead = rotate_yaw(place.yaw, Vec3::Z);
        place.translation += ahead * (velocity * STEP);
        place.yaw += spin * STEP;

        let rest = |foot: &Foot| place.translation + rotate_yaw(place.yaw, Vec3::X * foot.side);
        let astray = |foot: &Foot| !foot.down || (foot.at - rest(foot)).length() > 0.03;
        if velocity < 0.1 && !feet.iter().any(astray) {
            continue;
        }
        let pace = 0.9 + 0.2 * velocity;
        phase += pace * STEP;
        for (i, foot) in feet.iter_mut().enumerate() {
            let own = (phase + 0.5 * i as f64).rem_euclid(1.0);
            if own < DUTY {
                foot.down = true;
                continue;
            }
            if foot.down {
                foot.down = false;
                foot.left = foot.at;
            }
            let part = (own - DUTY) / (1.0 - DUTY);
            // It lands so far ahead that its place is under the body in the middle of its time down.
            let left = ((1.0 - own) + DUTY / 2.0) / pace;
            let land = rest(foot) + ahead * (velocity * left);
            let share = part * part * (3.0 - 2.0 * part);
            foot.at = foot.left.lerp(land, share);
            foot.at.y = 0.12 * (part * TAU / 2.0).sin();
        }
    }
    let track = |joint: &str, keys: &[(f64, [f64; 3])]| translation(joint, keys);
    let mut root = track("root", &keys[0]);
    root.rotation = Some(TrackKeys::Linear(turns));
    let long = keys[0].last().unwrap().0;
    let feet = [track("foot_l", &keys[1]), track("foot_r", &keys[2])];
    clip(name, long, [root].into_iter().chain(feet).collect())
}

fn graph(dice: &mut Dice) -> (GraphDef, Vec<SampledClip>) {
    let clips = vec![session("one", 150.0, dice), session("two", 90.0, dice)];
    let mut search = SearchDef::new("move", ["x", "z"]);
    search.clips = vec!["one".into(), "two".into()];
    search.joints = vec!["foot_l".into(), "foot_r".into()];
    search.turn = Some("turn".into());
    let def = GraphDef {
        parameters: vec![float("x", 0.0), float("z", 0.0), float("turn", 0.0)],
        clips: vec![clip_def("one", false), clip_def("two", false)],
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
    (def, clips)
}

/// Somebody who is told where to go.
struct Walker {
    animator: Animator,
    place: RootMotion,
    feet: [Vec3; 2],
    jumps: usize,
}

impl Walker {
    fn new(graph: &Arc<AnimGraph>) -> Self {
        let mut out = Self {
            animator: Animator::new(graph.clone()),
            place: RootMotion::ZERO,
            feet: [Vec3::ZERO; 2],
            jumps: 0,
        };
        out.go(Vec3::ZERO, 0.0);
        out
    }

    /// Goes on by a step. The velocity is in the world. Returns how fast the feet moved.
    fn go(&mut self, velocity: Vec3, heading: f64) -> [f64; 2] {
        let graph = self.animator.graph().clone();
        let own = rotate_yaw(-self.place.yaw, velocity);
        let turn = heading - self.place.yaw;
        let turn = (turn - TAU * (turn / TAU).round()).to_degrees();
        for (name, value) in [("x", own.x), ("z", own.z), ("turn", turn)] {
            let id = graph.param(name).unwrap();
            self.animator.set_float(id, value).unwrap();
        }
        let was = self.animator.playing("main").map(|(_, time)| time);
        self.animator.update(STEP).unwrap();
        let now = self.animator.playing("main").unwrap().1;
        if was.is_some_and(|was| (now - was - STEP).abs() > 1e-6) {
            self.jumps += 1;
        }
        self.place = self.place.then(self.animator.root_motion());
        let pose = self.animator.pose();
        let mut speeds = [0.0; 2];
        for ((joint, foot), speed) in [FOOT_L, FOOT_L + 1]
            .into_iter()
            .zip(&mut self.feet)
            .zip(&mut speeds)
        {
            let at =
                self.place.translation + rotate_yaw(self.place.yaw, pose.locals[joint].translation);
            *speed = (at - *foot).length() / STEP;
            *foot = at;
        }
        speeds
    }
}

/// How near two angles are.
fn between(a: f64, b: f64) -> f64 {
    let off = a - b;
    (off - TAU * (off / TAU).round()).abs()
}

#[test]
fn it_goes_where_it_is_told_with_its_feet_on_the_ground() {
    let (def, clips) = graph(&mut Dice(11));
    let graph = AnimGraph::compile(&def, &skeleton(), &clips).unwrap();
    let mut walker = Walker::new(&graph);
    let mut slides = Vec::new();
    for (what, velocity) in [
        ("stands", Vec3::ZERO),
        ("walks", Vec3::new(0.0, 0.0, 1.4)),
        ("runs", Vec3::new(0.0, 0.0, 3.0)),
        ("runs to the side", Vec3::new(3.0, 0.0, 0.0)),
        ("walks back", Vec3::new(-1.0, 0.0, -1.0)),
        ("stops", Vec3::ZERO),
    ] {
        let mut wanted = walker.place.yaw;
        if velocity.length() > 0.0 {
            wanted = velocity.x.atan2(velocity.z);
        }
        let mut arrived = None;
        let (mut from, mut jumps) = (walker.place, 0);
        for i in 0..180 {
            if i == 90 {
                (from, jumps) = (walker.place, walker.jumps);
            }
            let was = walker.place.translation;
            let speeds = walker.go(velocity, wanted);
            slides.push(speeds[0].min(speeds[1]));
            assert!(speeds[0].max(speeds[1]) < 14.0, "{what}: {speeds:?}");
            let now = (walker.place.translation - was) * (1.0 / STEP);
            if (now - velocity).length() < 0.35 {
                arrived.get_or_insert(i);
            }
        }
        // The actor needs half a second for a new speed, and 1.4 s to turn round for the way back.
        assert!(arrived.unwrap() < 85, "{what} after {arrived:?} steps");
        let gone = (walker.place.translation - from.translation) * (1.0 / 1.5);
        assert!((gone - velocity).length() < 0.12, "{what}: {gone:?}");
        assert!(
            between(walker.place.yaw, wanted) < 0.03,
            "{what}: {:?}",
            walker.place
        );
        let jumps = walker.jumps - jumps;
        assert!(jumps <= 4, "{what}: it jumps {jumps} times in 1.5 s");
    }
    // One foot is always on the ground, but for blends from one moment to another.
    slides.sort_by(f64::total_cmp);
    let part = |part: f64| slides[(slides.len() as f64 * part) as usize];
    assert!(
        part(0.5) < 0.03 && part(0.9) < 0.25 && part(0.99) < 1.5,
        "{} {} {}",
        part(0.5),
        part(0.9),
        part(0.99)
    );
}

#[test]
fn it_goes_on_from_the_pose_of_another_state() {
    let (mut def, mut clips) = graph(&mut Dice(5));
    // A walk with the same steps, from which it goes over at different times.
    clips.push(gait("walk", 1.0 / 1.18, 1.4 / 1.18, DUTY, 0.0));
    def.clips.push(clip_def("walk", true));
    def.parameters.push(trigger("go"));
    def.machines[0].states.push(clip_state("walk"));
    "walk".clone_into(&mut def.machines[0].entry);
    let mut go = on(TransitionDef::new(Some("walk"), "move"), "go");
    go.blend = TransitionBlend::Inertial;
    def.machines[0].transitions.push(go);
    let graph = AnimGraph::compile(&def, &skeleton(), &clips).unwrap();
    for wait in [40, 47, 55, 63, 70, 78, 86] {
        let mut walker = Walker::new(&graph);
        let ahead = Vec3::new(0.0, 0.0, 1.4);
        for _ in 0..wait {
            walker.go(ahead, 0.0);
        }
        let feet = |walker: &Walker| {
            let pose = walker.animator.pose();
            [FOOT_L, FOOT_L + 1].map(|foot| pose.locals[foot].translation)
        };
        let before = feet(&walker);
        let id = graph.param("go").unwrap();
        walker.animator.set_trigger(id).unwrap();
        walker.go(ahead, 0.0);
        assert_eq!(walker.animator.state("main"), Some("move"));
        // What it plays has the feet where they are, so there is hardly anything to blend.
        let (clip, time) = walker.animator.playing("main").unwrap();
        let clip = clips.iter().find(|known| known.name == clip).unwrap();
        let there = clip.sample(&skeleton(), time - STEP, false);
        for (foot, before) in [FOOT_L, FOOT_L + 1].into_iter().zip(before) {
            let off = there.locals[foot].translation - before;
            // In other moments it is up to 0.8 m away.
            assert!(off.length() < 0.2, "after {wait} steps: {off:?}");
        }
    }
}

#[test]
fn what_cannot_be_searched_is_told() {
    let (def, clips) = graph(&mut Dice(1));
    let told = |change: &dyn Fn(&mut GraphDef)| {
        let mut def = def.clone();
        change(&mut def);
        let error = AnimGraph::compile(&def, &skeleton(), &clips).unwrap_err();
        error.to_string()
    };
    assert!(told(&|def| def.root_motion = None).contains("needs \"root_motion\""));
    assert!(told(&|def| def.searches[0].clips.clear()).contains("at least one clip"));
    let nose = |def: &mut GraphDef| def.searches[0].joints.push("nose".into());
    assert!(told(&nose).contains("unknown joint \"nose\""));
    assert!(told(&|def| def.searches[0].every = -1.0).contains("every must be zero or more"));
    assert!(told(&|def| def.searches[0].velocity[1] = "y".into()).contains("\"y\""));
    let other = |def: &mut GraphDef| {
        def.machines[0].states[0].motion = MotionDef::Search("other".into());
    };
    assert!(told(&other).contains("unknown search \"other\""));
    let sync = |def: &mut GraphDef| {
        def.parameters.push(trigger("go"));
        def.machines[0].states.push(clip_state("one"));
        let mut go = on(TransitionDef::new(Some("one"), "move"), "go");
        go.sync = true;
        def.machines[0].transitions.push(go);
    };
    assert!(told(&sync).contains("sync needs looping states"));
}
