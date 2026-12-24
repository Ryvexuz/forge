use crate::support::*;
use animation_core::graph_def::*;

#[test]
fn every_contact_fires_once_at_the_step_that_crosses_it() {
    let (def, clips) = locomotion((0.5, 0.0), (0.5, 0.0), false);
    let mut c = Character::new(&def, &clips);
    // A one second cycle with contacts every half second, in steps of 0.375 s.
    let wanted: [&[&str]; 8] = [
        &["left"],
        &["right"],
        &["left"],
        &["right"],
        &[],
        &["left"],
        &["right"],
        &["left"],
    ];
    for (step, wanted) in wanted.iter().enumerate() {
        c.step(0.375);
        assert_eq!(c.events(), *wanted, "step {step}");
    }
}

#[test]
fn a_long_step_reports_every_cycle_in_order() {
    let (def, clips) = locomotion((0.5, 0.0), (0.5, 0.0), false);
    let mut c = Character::new(&def, &clips);
    c.step(10.25);
    let events = c.animator.events();
    assert_eq!(events.len(), 21);
    for (k, (e, name)) in events.iter().zip(c.events()).enumerate() {
        assert_eq!(name, ["left", "right"][k % 2]);
        close(e.at, k as f64 * 0.5 / 10.25, 1e-9);
        close(e.weight, 1.0, 1e-12);
    }
}

/// Contacts alternate, and by phase `p` there have been `floor(2p) + 1`.
fn alternate(seen: &mut Vec<String>, c: &Character) {
    for name in c.events() {
        assert_eq!(name, ["left", "right"][seen.len() % 2], "after {seen:?}");
        seen.push(name);
    }
}

#[test]
fn a_moving_blend_fires_each_contact_once() {
    let (def, clips) = locomotion((0.5, 0.0), (0.5, 0.0), false);
    let mut c = Character::new(&def, &clips);
    let mut random = Random(9);
    let mut seen = Vec::new();
    let mut phase = 0.0f64;
    for _ in 0..2000 {
        let run = random.next();
        c.set("speed", WALK_AT + run * (RUN_AT - WALK_AT));
        let dt = random.next() * 0.3;
        phase += dt / (WALK_TIME + run * (RUN_TIME - WALK_TIME));
        c.step(dt);
        alternate(&mut seen, &c);
        assert_eq!(seen.len(), (2.0 * phase + 1e-9).floor() as usize + 1);
    }
}

#[test]
fn a_change_of_leading_clip_neither_repeats_nor_drops_a_contact() {
    // The run marks its contacts 5% later in the cycle than the walk.
    let (mut def, clips) = locomotion((0.5, 0.0), (0.5, 0.0), false);
    def.clips[1].events = named(&[("left", 0.05 * RUN_TIME), ("right", 0.55 * RUN_TIME)]);
    let mut c = Character::new(&def, &clips);
    let mut random = Random(13);
    let mut seen = Vec::new();
    let mut phase = 0.0f64;
    let mut step = 0;
    // Weights swing either side of one half, so the leader keeps changing.
    while step < 4000 || !(0.2..0.8).contains(&(2.0 * phase).fract()) {
        let run = if step % 2 == 0 { 0.4 } else { 0.6 };
        c.set("speed", WALK_AT + run * (RUN_AT - WALK_AT));
        let dt = random.next() * 0.04;
        phase += dt / (WALK_TIME + run * (RUN_TIME - WALK_TIME));
        c.step(dt);
        alternate(&mut seen, &c);
        step += 1;
    }
    assert_eq!(seen.len(), (2.0 * phase).floor() as usize + 1);
}

fn walk_then_run(sync: bool) -> Character {
    let (mut def, clips) = locomotion((0.5, 0.0), (0.5, 0.0), false);
    let mut fade = on(TransitionDef::new(Some("walk"), "run"), "go");
    fade.duration = 1.0;
    fade.ease = EaseDef::Linear;
    fade.sync = sync;
    def.parameters.push(trigger("go"));
    def.blend_spaces.clear();
    def.machines = vec![machine(
        "main",
        vec![clip_state("walk"), clip_state("run")],
        vec![fade],
    )];
    Character::new(&def, &clips)
}

#[test]
fn a_synced_fade_shares_one_set_of_contacts() {
    let mut c = walk_then_run(true);
    let mut seen = Vec::new();
    let mut phase = 0.0f64;
    let dt = 1.0 / 64.0;
    let mut faded = 0.0f64;
    for step in 0..256 {
        if step == 40 {
            c.fire("go");
        }
        if step >= 40 {
            faded = (faded + dt).min(1.0);
        }
        phase += dt / (WALK_TIME + faded * (RUN_TIME - WALK_TIME));
        c.step(dt);
        alternate(&mut seen, &c);
        assert_eq!(seen.len(), (2.0 * phase + 1e-9).floor() as usize + 1);
    }
}

#[test]
fn an_unsynced_fade_reports_both_motions_with_their_share() {
    let mut c = walk_then_run(false);
    c.step(0.25);
    assert_eq!(c.events(), ["left"]);
    c.fire("go");
    c.step(0.25);
    // The walk reaches its right contact; the run starts on its left one.
    let got: Vec<(String, u16, f64)> = c
        .animator
        .events()
        .iter()
        .zip(c.events())
        .map(|(e, name)| (name, e.clip, e.weight))
        .collect();
    assert_eq!(got.len(), 2);
    let run = got.iter().find(|e| e.0 == "left").unwrap();
    let walk = got.iter().find(|e| e.0 == "right").unwrap();
    assert_eq!(c.animator.graph().clip_name(run.1), "run");
    assert_eq!(c.animator.graph().clip_name(walk.1), "walk");
    close(run.2, 0.25, 1e-12);
    close(walk.2, 0.75, 1e-12);
}

#[test]
fn a_clip_that_stops_fires_its_events_once() {
    let mut swing = clip_def("swing", false);
    swing.events = named(&[("start", 0.0), ("hit", 0.5), ("done", 1.0)]);
    let def = GraphDef {
        clips: vec![swing],
        machines: vec![machine("main", vec![clip_state("swing")], Vec::new())],
        layers: vec![layer("base", "main")],
        ..GraphDef::default()
    };
    let mut c = Character::new(&def, &[clip("swing", 1.0, Vec::new())]);
    let mut all = Vec::new();
    for _ in 0..40 {
        c.step(0.125);
        all.extend(c.events());
    }
    assert_eq!(all, ["start", "hit", "done"]);
}

#[test]
fn a_zero_step_fires_the_starting_event_and_nothing_twice() {
    let (def, clips) = locomotion((0.5, 0.0), (0.5, 0.0), false);
    let mut c = Character::new(&def, &clips);
    c.step(0.0);
    assert_eq!(c.events(), ["left"]);
    c.step(0.0);
    assert!(c.events().is_empty());
    c.step(0.25);
    assert!(c.events().is_empty());
}

#[test]
fn a_finished_one_shot_does_not_repeat_when_the_leading_clip_changes() {
    // The two marks sit at opposite ends of their clips.
    let mut late = clip_def("late", false);
    late.events = named(&[("done", 1.0)]);
    let mut early = clip_def("early", false);
    early.events = named(&[("done", 0.0)]);
    let sample = |clip: &str, at: f64| BlendSampleDef {
        clip: clip.into(),
        at: vec![at],
    };
    let def = GraphDef {
        parameters: vec![float("x", 0.0)],
        clips: vec![late, early],
        blend_spaces: vec![BlendSpaceDef {
            name: "both".into(),
            axes: vec!["x".into()],
            samples: vec![sample("late", 0.0), sample("early", 1.0)],
        }],
        machines: vec![machine(
            "main",
            vec![state("swing", MotionDef::BlendSpace("both".into()))],
            Vec::new(),
        )],
        layers: vec![layer("base", "main")],
        ..GraphDef::default()
    };
    let clips = [
        clip("late", 1.0, Vec::new()),
        clip("early", 1.0, Vec::new()),
    ];
    let mut c = Character::new(&def, &clips);
    let mut all = Vec::new();
    for step in 0..40 {
        if step == 20 {
            c.set("x", 1.0);
        }
        c.step(0.125);
        all.extend(c.events());
    }
    assert_eq!(all, ["done"]);
}
