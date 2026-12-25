//! Clips that end where the game wants them to.

use std::f64::consts::FRAC_PI_2;

use animation_core::clip::SampledClip;
use animation_core::graph::AnimGraph;
use animation_core::graph_def::*;
use animation_core::math::Vec3;
use animation_core::{RootMotionDef, rotate_yaw};

use crate::support::*;

const STEP: f64 = 1.0 / 60.0;
const LEDGE: &str = "ledge";

/// Stands for a moment, climbs up 1 m in half a second, then goes 1 m ahead in another half. The
/// hand is half a metre ahead of the figure in the end.
fn climb() -> SampledClip {
    let way = [
        (0.0, [0.0, 0.0, 0.0]),
        (0.2, [0.0, 0.0, 0.0]),
        (0.7, [0.0, 1.0, 0.0]),
        (1.2, [0.0, 1.0, 1.0]),
        (1.5, [0.0, 1.0, 1.2]),
    ];
    let hand = [(0.0, [0.0, 0.0, 0.0]), (1.2, [0.1, 0.2, 0.5])];
    clip(
        "climb",
        1.5,
        vec![translation("root", &way), translation("arm", &hand)],
    )
}

fn warp(joint: Option<&str>) -> WarpDef {
    WarpDef {
        name: LEDGE.into(),
        clip: "climb".into(),
        from: 0.2,
        to: 1.2,
        joint: joint.map(str::to_owned),
    }
}

fn graph(warps: Vec<WarpDef>) -> GraphDef {
    let mut goes = on(TransitionDef::new(Some("walk"), "climb"), "go");
    goes.duration = 0.0;
    GraphDef {
        parameters: vec![trigger("go")],
        clips: vec![clip_def("walk", true), clip_def("climb", false)],
        machines: vec![machine(
            "main",
            vec![clip_state("walk"), clip_state("climb")],
            vec![goes],
        )],
        layers: vec![layer("base", "main")],
        root_motion: Some(RootMotionDef {
            joint: "root".into(),
            vertical: true,
            rotation: true,
        }),
        warps,
        ..GraphDef::default()
    }
}

fn climber(joint: Option<&str>) -> Character {
    let clips = [gait("walk", 1.0, 1.5, 0.5, 0.0), climb()];
    Character::new(&graph(vec![warp(joint)]), &clips)
}

/// A step on the way to a place in the world. Says whether the stretch is over.
fn go(who: &mut Character, seconds: f64, place: Vec3, yaw: Option<f64>) -> bool {
    who.animator.update(seconds).unwrap();
    let Some(warping) = who.animator.warping() else {
        who.world = who.world.then(who.animator.root_motion());
        return false;
    };
    assert_eq!(warping.name(), LEDGE);
    let away = rotate_yaw(-who.world.yaw, place - who.world.translation);
    let motion = warping.toward(away, yaw.map(|yaw| yaw - who.world.yaw));
    who.world = who.world.then(motion);
    warping.ends()
}

fn near(a: Vec3, b: Vec3, tolerance: f64) {
    assert!((a - b).length() <= tolerance, "{a:?} is not at {b:?}");
}

#[test]
fn what_is_missing_comes_while_the_clip_goes_that_way() {
    let mut who = climber(None);
    who.fire("go");
    let ledge = Vec3::new(0.4, 1.7, 1.6);
    let (mut before, mut fastest) = (who.world.translation, Vec3::ZERO);
    for step in 0..72 {
        let over = go(&mut who, STEP, ledge, None);
        let now = who.world.translation;
        let way = now - before;
        before = now;
        fastest.y = fastest.y.max(way.y);
        fastest.z = fastest.z.max(way.z);
        assert_eq!(over, step == 71);
        // While it rises it hardly goes ahead, and the other way round.
        if step == 40 {
            assert!(now.y > 1.6 && now.x.hypot(now.z) < 0.1, "{now:?}");
        }
    }
    near(who.world.translation, ledge, 1e-9);
    close(who.world.yaw, 0.0, 1e-9);
    // 1.7 m instead of 1 in half a second, and 1.6 m: in each step as much more as in the clip.
    close(fastest.y, 1.7 * STEP / 0.5, 0.002);
    close(fastest.z, 1.6 * STEP / 0.5, 0.004);
    // After the stretch the clip goes on by itself.
    for _ in 0..30 {
        go(&mut who, STEP, Vec3::ZERO, None);
    }
    near(
        who.world.translation,
        ledge + Vec3::new(0.0, 0.0, 0.2),
        1e-9,
    );
}

#[test]
fn it_arrives_whatever_the_steps_are_and_while_it_turns() {
    let ledge = Vec3::new(-1.5, 0.6, 0.2);
    for seconds in [0.004, STEP, 0.05, 0.13, 2.0] {
        let mut who = climber(None);
        who.world.yaw = 0.3;
        who.fire("go");
        let end = |seconds: f64| (seconds - 1.2).clamp(0.0, 0.3) / 0.3 * 0.2;
        let mut time = 0.0;
        loop {
            time += seconds;
            if go(&mut who, seconds, ledge, Some(-FRAC_PI_2)) {
                break;
            }
            assert!(time < 1.3);
        }
        // It looks along -x, and has gone on since.
        let ledge = ledge + Vec3::new(-end(time), 0.0, 0.0);
        near(who.world.translation, ledge, 1e-9);
        let turn = (who.world.yaw + FRAC_PI_2).rem_euclid(std::f64::consts::TAU);
        close(turn.min(std::f64::consts::TAU - turn), 0.0, 1e-9);
    }
}

#[test]
fn a_hand_arrives_instead_of_the_figure() {
    let mut who = climber(Some("arm"));
    who.fire("go");
    let hold = Vec3::new(2.0, 3.0, 1.0);
    while !go(&mut who, STEP, hold, Some(FRAC_PI_2)) {}
    near(who.joint(ARM), hold, 0.0001);
    close(who.world.yaw, FRAC_PI_2, 1e-9);
}

#[test]
fn it_follows_a_place_that_moves_even_if_it_begins_in_a_fade() {
    let mut def = graph(vec![warp(None)]);
    def.machines[0].transitions[0].duration = 0.4;
    let clips = [gait("walk", 1.0, 1.5, 0.5, 0.0), climb()];
    let mut who = Character::new(&def, &clips);
    for _ in 0..20 {
        go(&mut who, STEP, Vec3::ZERO, None);
    }
    who.fire("go");
    let mut boat = who.world.translation + Vec3::new(0.0, 1.2, 1.0);
    loop {
        boat.x += 0.5 * STEP;
        if go(&mut who, STEP, boat, None) {
            break;
        }
    }
    near(who.world.translation, boat, 1e-9);
}

#[test]
fn graphs_that_say_nonsense_about_it_are_refused() {
    let clips = [gait("walk", 1.0, 1.5, 0.5, 0.0), climb()];
    let error = |def: &GraphDef| {
        let made = AnimGraph::compile(def, &skeleton(), &clips);
        made.unwrap_err().to_string()
    };
    let with = |change: fn(&mut WarpDef)| {
        let mut warp = warp(None);
        change(&mut warp);
        error(&graph(vec![warp]))
    };
    assert!(with(|w| w.clip = "walk".into()).contains("loops"));
    assert!(with(|w| w.clip = "run".into()).contains("unknown clip \"run\""));
    assert!(with(|w| w.joint = Some("tail".into())).contains("unknown joint \"tail\""));
    assert!(with(|w| w.to = 1.6).contains("within the 1.5 s"));
    assert!(with(|w| w.from = 1.2).contains("must follow"));
    assert!(with(|w| w.from = f64::NAN).contains("must follow"));
    let mut later = warp(None);
    later.from = 1.1;
    later.to = 1.4;
    let twice = error(&graph(vec![warp(None), later.clone()]));
    assert!(twice.contains("overlaps \"ledge\""), "{twice}");
    later.from = 1.2;
    let clips_ok = AnimGraph::compile(&graph(vec![warp(None), later]), &skeleton(), &clips);
    assert_eq!(clips_ok.unwrap().warps().collect::<Vec<_>>(), [LEDGE; 2]);
    let mut still = graph(vec![warp(None)]);
    still.root_motion = None;
    assert!(error(&still).contains("root_motion"));
}

#[test]
fn it_is_in_the_file_and_goes_along_with_its_clip() {
    let mut def = graph(vec![warp(Some("arm")), warp(None)]);
    let read = GraphDef::from_json(&def.to_json().unwrap()).unwrap();
    assert_eq!(read, def);
    let clip = animation_core::graph_edit::Part::Clip("climb");
    def.rename(clip, "vault").unwrap();
    assert!(def.warps.iter().all(|warp| warp.clip == "vault"));
    def.machines[0].states.truncate(1);
    def.machines[0].transitions.clear();
    let clip = animation_core::graph_edit::Part::Clip("vault");
    def.remove(clip).unwrap();
    assert_eq!(def.warps, []);
}
