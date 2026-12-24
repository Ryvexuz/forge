use crate::support::*;
use animation_core::clip::SampledClip;
use animation_core::graph_def::*;

/// A clip whose spine sits at `x = from + rate * t`.
fn slider(name: &str, from: f64, rate: f64) -> SampledClip {
    clip(
        name,
        10.0,
        vec![translation(
            "spine",
            &[
                (0.0, [from, 0.3, 0.0]),
                (10.0, [from + 10.0 * rate, 0.3, 0.0]),
            ],
        )],
    )
}

fn sliders() -> Vec<SampledClip> {
    vec![
        slider("a", 0.0, 0.2),
        slider("b", 3.0, -0.3),
        slider("c", 1.0, 0.5),
    ]
}

fn graph(transitions: Vec<TransitionDef>) -> GraphDef {
    GraphDef {
        parameters: vec![float("x", 0.0), trigger("go"), trigger("on")],
        clips: ["a", "b", "c"].map(|n| clip_def(n, false)).to_vec(),
        machines: vec![machine(
            "main",
            vec![clip_state("a"), clip_state("b"), clip_state("c")],
            transitions,
        )],
        layers: vec![layer("base", "main")],
        ..GraphDef::default()
    }
}

fn character(transitions: Vec<TransitionDef>) -> Character {
    Character::new(&graph(transitions), &sliders())
}

fn x(c: &Character) -> f64 {
    c.local(SPINE).translation.x
}

#[test]
fn a_linear_cross_fade_is_the_weighted_sum_of_both_clips() {
    let mut fade = on(TransitionDef::new(Some("a"), "b"), "go");
    fade.duration = 0.5;
    fade.ease = EaseDef::Linear;
    let mut c = character(vec![fade]);
    c.step(1.0);
    close(x(&c), 0.2, 1e-12);
    c.fire("go");
    c.step(0.25);
    // Half of a at t = 1.25 and half of b at t = 0.25.
    close(x(&c), 0.5 * 0.25 + 0.5 * (3.0 - 0.075), 1e-12);
    assert_eq!(c.animator.state("main"), Some("b"));
    let parts: Vec<_> = c.animator.blending("main").collect();
    assert_eq!((parts[0].0, parts[1].0), ("a", "b"));
    close(parts[0].1, 0.5, 1e-12);
    c.step(0.25);
    close(x(&c), 3.0 - 0.15, 1e-12);
    assert_eq!(c.animator.blending("main").count(), 1);
}

#[test]
fn a_bezier_ease_shapes_the_fade() {
    let mut fade = on(TransitionDef::new(Some("a"), "b"), "go");
    fade.duration = 1.0;
    // Symmetric control points pass through (0.5, 0.5).
    fade.ease = EaseDef::Bezier([0.42, 0.0, 0.58, 1.0]);
    let mut c = character(vec![fade]);
    c.fire("go");
    c.step(0.5);
    close(x(&c), 0.5 * 0.1 + 0.5 * 2.85, 1e-9);
}

#[test]
fn the_lowest_priority_number_wins() {
    let mut late = when(
        TransitionDef::new(Some("a"), "b"),
        "x",
        CompareOp::Greater,
        0.5,
    );
    late.priority = 2;
    let mut first = when(
        TransitionDef::new(Some("a"), "c"),
        "x",
        CompareOp::Greater,
        0.5,
    );
    first.priority = 1;
    let mut c = character(vec![late, first]);
    c.step(0.1);
    assert_eq!(c.animator.state("main"), Some("a"));
    c.set("x", 1.0);
    c.step(0.1);
    assert_eq!(c.animator.state("main"), Some("c"));
}

#[test]
fn every_comparison_is_applied_and_conditions_combine() {
    use CompareOp::*;
    for (op, below, at, above) in [
        (Greater, false, false, true),
        (GreaterEqual, false, true, true),
        (Less, true, false, false),
        (LessEqual, true, true, false),
        (Equal, false, true, false),
        (NotEqual, true, false, true),
    ] {
        for (value, taken) in [(0.0, below), (1.0, at), (2.0, above)] {
            let mut c = character(vec![when(TransitionDef::new(Some("a"), "b"), "x", op, 1.0)]);
            c.set("x", value);
            c.step(0.1);
            assert_eq!(
                c.animator.state("main") == Some("b"),
                taken,
                "{op:?} {value}"
            );
        }
    }
    // Both must hold.
    let both = on(
        when(TransitionDef::new(Some("a"), "b"), "x", Greater, 0.5),
        "go",
    );
    let mut c = character(vec![both]);
    c.fire("go");
    c.step(0.1);
    assert_eq!(c.animator.state("main"), Some("a"));
    c.set("x", 1.0);
    c.step(0.1);
    assert_eq!(c.animator.state("main"), Some("b"), "the trigger waited");
}

#[test]
fn exit_time_waits_for_the_phase() {
    let mut back = TransitionDef::new(Some("a"), "b");
    back.exit_time = Some(0.08);
    let mut c = character(vec![back]);
    // Phase advances 0.0125 a step and passes 0.08 during the seventh.
    for _ in 0..7 {
        c.step(0.125);
        assert_eq!(c.animator.state("main"), Some("a"));
    }
    c.step(0.125);
    assert_eq!(c.animator.state("main"), Some("b"));
}

#[test]
fn exit_time_on_a_loop_is_met_once_per_cycle() {
    let mut fade = on(TransitionDef::new(Some("walk"), "run"), "go");
    fade.exit_time = Some(1.0);
    let (mut def, clips) = locomotion((0.5, 0.0), (0.5, 0.0), false);
    def.parameters.push(trigger("go"));
    def.blend_spaces.clear();
    def.machines = vec![machine(
        "main",
        vec![clip_state("walk"), clip_state("run")],
        vec![fade],
    )];
    let mut c = Character::new(&def, &clips);
    c.step(1.375);
    c.fire("go");
    // The cycle that ended during the last step has been passed; wait for the
    // next end at t = 2.
    let mut t = 1.375;
    while c.animator.state("main") == Some("walk") {
        c.step(0.125);
        t += 0.125;
        assert!(t < 3.0);
    }
    close(t, 2.125, 1e-12);
}

#[test]
fn a_trigger_is_used_up_by_the_transition_that_takes_it() {
    let mut c = character(vec![
        on(TransitionDef::new(Some("a"), "b"), "go"),
        on(TransitionDef::new(Some("b"), "a"), "on"),
    ]);
    c.fire("go");
    c.step(0.1);
    assert_eq!(c.animator.state("main"), Some("b"));
    c.fire("on");
    c.step(0.1);
    assert_eq!(c.animator.state("main"), Some("a"));
    c.step(0.1);
    assert_eq!(c.animator.state("main"), Some("a"), "go fired twice");
}

#[test]
fn an_any_state_transition_does_not_restart_its_own_target() {
    let mut c = character(vec![when(
        TransitionDef::new(None, "c"),
        "x",
        CompareOp::Greater,
        0.5,
    )]);
    c.set("x", 1.0);
    for _ in 0..10 {
        c.step(0.125);
    }
    // Restarting every step would leave c's clip at its first frame.
    close(x(&c), 1.0 + 0.5 * 1.25, 1e-12);
}

#[test]
fn only_an_interruptible_fade_can_be_cut_into() {
    for interruptible in [false, true] {
        let mut first = on(TransitionDef::new(Some("a"), "b"), "go");
        first.duration = 0.5;
        first.interruptible = interruptible;
        let mut c = character(vec![first, on(TransitionDef::new(Some("b"), "c"), "on")]);
        c.fire("go");
        c.step(0.25);
        c.fire("on");
        c.step(0.125);
        let expected = if interruptible { "c" } else { "b" };
        assert_eq!(c.animator.state("main"), Some(expected));
        c.step(0.25);
        c.step(0.125);
        assert_eq!(c.animator.state("main"), Some("c"));
    }
}

const DT: f64 = 1.0 / 240.0;

/// Largest change of the spine's velocity from one step to the next, over a
/// fade from a to b that is interrupted by a fade to c, with `rate` steps per
/// second.
fn jolt(blend: TransitionBlend, ease: EaseDef, rate: u32) -> f64 {
    let mut first = on(TransitionDef::new(Some("a"), "b"), "go");
    let mut second = on(TransitionDef::new(Some("b"), "c"), "on");
    for t in [&mut first, &mut second] {
        t.duration = 0.4;
        t.blend = blend;
        t.ease = ease;
    }
    let mut c = character(vec![first, second]);
    let dt = 1.0 / f64::from(rate);
    let mut previous = 0.0;
    let mut velocity = 0.2;
    let mut jerk = 0.0f64;
    // Fade to b at 1 s, cut to c 0.15 s later, look for 2 s in all.
    for step in 0..2 * rate {
        if step == rate {
            c.fire("go");
        }
        if step == rate * 23 / 20 {
            c.fire("on");
        }
        c.step(dt);
        let v = (x(&c) - previous) / dt;
        jerk = jerk.max((v - velocity).abs());
        assert!(v.abs() < 25.0, "position jumps: {v} m/s at step {step}");
        previous = x(&c);
        velocity = v;
    }
    // Both fades are over: only c is left, 0.85 s after it started.
    close(x(&c), 1.0 + 0.5 * 0.85, 1e-9);
    jerk
}

#[test]
fn eased_and_inertial_fades_keep_position_and_velocity_continuous() {
    // Where velocity is continuous, its change per step is acceleration times
    // the step, so quartering the step about quarters it. A jump in velocity
    // would stay the same size.
    for (blend, ease) in [
        (TransitionBlend::CrossFade, EaseDef::SineInOut),
        (TransitionBlend::CrossFade, EaseDef::CubicInOut),
        (TransitionBlend::Inertial, EaseDef::Linear),
    ] {
        let coarse = jolt(blend, ease, 240);
        let fine = jolt(blend, ease, 960);
        assert!(
            fine < coarse / 3.0,
            "{blend:?} {ease:?}: velocity jumps, {coarse} then {fine}"
        );
    }
    // A linear cross-fade is continuous in position only.
    let coarse = jolt(TransitionBlend::CrossFade, EaseDef::Linear, 240);
    let fine = jolt(TransitionBlend::CrossFade, EaseDef::Linear, 960);
    assert!(fine > 0.8 * coarse && fine > 5.0, "{coarse} then {fine}");
}

#[test]
fn an_inertial_switch_starts_with_the_old_pose_and_velocity() {
    let mut cut = on(TransitionDef::new(Some("a"), "b"), "go");
    cut.blend = TransitionBlend::Inertial;
    cut.duration = 0.4;
    let mut c = character(vec![cut]);
    c.step(1.0 - DT);
    c.step(DT);
    c.fire("go");
    c.step(DT);
    // Still moving at a's 0.2 m/s, within what 0.4 s of decay changes in a step.
    close((x(&c) - 0.2) / DT, 0.2, 0.05);
    assert_eq!(c.animator.blending("main").count(), 1);
    for _ in 0..96 {
        c.step(DT);
    }
    close(x(&c), 3.0 - 0.3 * 97.0 * DT, 1e-12);
}

#[test]
fn rapid_switching_stays_continuous() {
    let mut there = when(
        TransitionDef::new(Some("a"), "b"),
        "x",
        CompareOp::Greater,
        0.5,
    );
    let mut back = when(
        TransitionDef::new(Some("b"), "a"),
        "x",
        CompareOp::Less,
        0.5,
    );
    there.duration = 0.4;
    back.duration = 0.4;
    let mut c = character(vec![there, back]);
    let mut previous = 0.0;
    let mut most = 0;
    for step in 0..600 {
        c.set("x", f64::from((step / 7) % 2));
        c.step(DT);
        assert!((x(&c) - previous).abs() < 25.0 * DT, "jump at step {step}");
        previous = x(&c);
        most = most.max(c.animator.blending("main").count());
    }
    assert_eq!(most, 4);
}

#[test]
fn a_nested_machine_starts_over_each_time_it_is_entered() {
    let mut def = graph(Vec::new());
    def.machines = vec![
        machine(
            "main",
            vec![
                state("ground", MotionDef::Machine("ground".into())),
                clip_state("c"),
            ],
            vec![
                on(TransitionDef::new(Some("ground"), "c"), "go"),
                on(TransitionDef::new(Some("c"), "ground"), "on"),
            ],
        ),
        machine(
            "ground",
            vec![clip_state("a"), clip_state("b")],
            vec![when(
                TransitionDef::new(Some("a"), "b"),
                "x",
                CompareOp::Greater,
                0.5,
            )],
        ),
    ];
    let mut c = Character::new(&def, &sliders());
    c.step(0.5);
    close(x(&c), 0.1, 1e-12);
    c.set("x", 1.0);
    c.step(0.5);
    assert_eq!(c.animator.state("ground"), Some("b"));
    c.set("x", 0.0);
    c.fire("go");
    c.step(0.5);
    c.step(0.5);
    assert_eq!(c.animator.state("main"), Some("c"));
    close(x(&c), 1.5, 1e-12);
    c.fire("on");
    c.step(0.5);
    assert_eq!(c.animator.state("main"), Some("ground"));
    assert_eq!(c.animator.state("ground"), Some("a"));
    c.step(0.5);
    close(x(&c), 0.2, 1e-12);
}

#[test]
fn an_inertial_switch_may_return_to_a_machine_that_is_still_fading_out() {
    let mut back = on(TransitionDef::new(Some("c"), "ground"), "on");
    back.blend = TransitionBlend::Inertial;
    let mut away = on(TransitionDef::new(Some("ground"), "c"), "go");
    away.duration = 1.0;
    let mut def = graph(Vec::new());
    def.machines = vec![
        machine(
            "main",
            vec![
                state("ground", MotionDef::Machine("ground".into())),
                clip_state("c"),
            ],
            vec![away, back],
        ),
        machine("ground", vec![clip_state("a")], Vec::new()),
    ];
    def.clips.retain(|c| c.name != "b");
    let mut c = Character::new(&def, &sliders());
    c.fire("go");
    c.step(0.25);
    c.fire("on");
    c.step(0.25);
    assert_eq!(c.animator.state("main"), Some("ground"));
    assert_eq!(c.animator.blending("main").count(), 1);
}
