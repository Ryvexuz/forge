use crate::support::*;
use animation_core::AnimError;
use animation_core::animator::Animator;
use animation_core::clip::SampledClip;
use animation_core::graph::AnimGraph;
use animation_core::graph_def::*;
use std::sync::Arc;

/// A graph using every part of the data form.
pub fn everything() -> (GraphDef, Vec<SampledClip>) {
    let (mut def, mut clips) = locomotion((0.6, 0.0), (0.35, 0.2), true);
    clips.push(clip(
        "idle",
        2.0,
        vec![roll("arm", &[(0.0, 0.0), (1.0, 8.0), (2.0, 0.0)])],
    ));
    clips.push(clip(
        "jab",
        0.5,
        vec![roll("arm", &[(0.0, 0.0), (0.25, 80.0), (0.5, 0.0)])],
    ));
    def.clips.push(clip_def("idle", true));
    let mut jab = clip_def("jab", false);
    jab.events = named(&[("hit", 0.25)]);
    def.clips.push(jab);
    def.parameters = vec![
        ParameterDef {
            name: "speed".into(),
            kind: ParameterKind::Float {
                default: 0.0,
                smoothing_hz: Some(3.0),
            },
        },
        float("breath", 0.5),
        ParameterDef {
            name: "armed".into(),
            kind: ParameterKind::Bool { default: true },
        },
        trigger("jab"),
    ];
    let mut start = when(
        TransitionDef::new(Some("idle"), "move"),
        "speed",
        CompareOp::Greater,
        0.5,
    );
    start.blend = TransitionBlend::Inertial;
    let mut stop = when(
        TransitionDef::new(Some("move"), "idle"),
        "speed",
        CompareOp::LessEqual,
        0.5,
    );
    stop.ease = EaseDef::Bezier([0.25, 0.1, 0.25, 1.0]);
    stop.priority = 3;
    let strike = when(
        on(TransitionDef::new(None, "strike"), "jab"),
        "armed",
        CompareOp::IsTrue,
        0.0,
    );
    let mut recover = TransitionDef::new(Some("strike"), "idle");
    recover.exit_time = Some(0.8);
    recover.interruptible = false;
    let mut moving = state("move", MotionDef::BlendSpace("gait".into()));
    moving.speed_param = None;
    let mut breathe = clip_state("idle");
    breathe.speed = 0.75;
    breathe.speed_param = Some("breath".into());
    def.machines = vec![
        machine(
            "main",
            vec![
                state("ground", MotionDef::Machine("ground".into())),
                clip_state("jab"),
            ],
            Vec::new(),
        ),
        machine("ground", vec![breathe.clone(), moving], vec![start, stop]),
        machine("arms", vec![breathe], Vec::new()),
    ];
    def.machines[0].states[1].name = "strike".into();
    def.machines[0].transitions = vec![strike, {
        let mut t = recover;
        t.to = "ground".into();
        t
    }];
    let mut arms = layer("arms", "arms");
    arms.mode = LayerMode::Additive(AdditiveReference::RestPose);
    arms.mask = vec![MaskDef {
        joint: "spine".into(),
        weight: 0.8,
        descendants: true,
    }];
    arms.weight_param = Some("breath".into());
    def.layers = vec![layer("base", "main"), arms];
    (def, clips)
}

#[test]
fn a_saved_graph_reads_back_unchanged() {
    let (mut def, _) = everything();
    def.feet = vec![FootDef {
        joint: "foot_l".into(),
        reach: 0.3,
    }];
    def.dangle = vec![
        DangleDef::new("cape"),
        DangleDef {
            hertz: 0.0,
            air: 3.5,
            ..DangleDef::new("tail")
        },
    ];
    let mut search = SearchDef::new("moves", ["speed", "breath"]);
    search.clips = vec!["idle".into(), "walk".into()];
    search.joints = vec!["foot_l".into()];
    search.steer = 0.0;
    def.searches = vec![search.clone()];
    search.name = "turns".into();
    search.turn = Some("speed".into());
    search.mirrored = true;
    def.searches.push(search);
    def.clips[1].mirror = true;
    def.sides = [("ear".to_owned(), "other ear".to_owned())].into();
    let mut finds = state("finds", MotionDef::Search("turns".into()));
    finds.at = Some([1.0, 2.0]);
    def.machines[0].states.push(finds);
    def.machines[0].states[1].at = Some([120.0, -40.5]);
    let json = def.to_json().unwrap();
    assert!(json.contains("\"animation-graph\""));
    assert_eq!(GraphDef::from_json(&json).unwrap(), def);
}

#[test]
fn a_hand_written_graph_gets_the_documented_defaults() {
    let def = GraphDef::from_json(
        r#"{"format":"animation-graph","version":1,
            "clips":[{"name":"a"}],
            "machines":[{"name":"m","entry":"s","states":[{"name":"s","clip":"a"}],
                         "transitions":[{"from":"*","to":"s","exit_time":1}]}],
            "layers":[{"name":"base","machine":"m"}]}"#,
    )
    .unwrap();
    assert!(def.clips[0].looping);
    assert_eq!(def.machines[0].states[0].speed, 1.0);
    let t = &def.machines[0].transitions[0];
    let mut wanted = TransitionDef::new(None, "s");
    wanted.exit_time = Some(1.0);
    assert_eq!(*t, wanted);
    assert_eq!(def.layers[0].weight, 1.0);
}

fn refused(change: impl FnOnce(&mut GraphDef), wanted: &str) {
    let (mut def, clips) = everything();
    change(&mut def);
    let message = match AnimGraph::compile(&def, &skeleton(), &clips) {
        Ok(_) => panic!("accepted a graph that should fail with {wanted:?}"),
        Err(e) => e.to_string(),
    };
    assert!(
        message.contains(wanted),
        "{message:?} does not say {wanted:?}"
    );
}

#[test]
fn mistakes_are_refused_with_where_and_what() {
    AnimGraph::compile(&everything().0, &skeleton(), &everything().1).unwrap();
    refused(
        |d| d.machines[0].entry = "x".into(),
        "machines.main.entry: unknown state \"x\"",
    );
    refused(
        |d| d.machines[1].transitions[0].to = "x".into(),
        "machines.ground.transitions[0]: unknown state \"x\"",
    );
    refused(
        |d| d.machines[1].transitions[0].when[0].param = "x".into(),
        "unknown parameter \"x\"",
    );
    refused(
        |d| d.machines[1].transitions[0].when[0].op = CompareOp::IsTrue,
        "does not fit the type",
    );
    refused(
        |d| d.machines[1].transitions[0].when.clear(),
        "fire at once",
    );
    refused(
        |d| d.machines[1].transitions[0].duration = -1.0,
        "duration must be zero or more",
    );
    refused(
        |d| d.machines[0].transitions[0].exit_time = Some(0.5),
        "exit_time needs a named source state",
    );
    refused(
        |d| d.machines[0].transitions[1].exit_time = Some(1.5),
        "phase from 0 to 1",
    );
    refused(
        |d| d.machines[0].transitions[0].sync = true,
        "a machine state cannot be synced",
    );
    refused(
        |d| d.machines[0].transitions[1].sync = true,
        "sync needs looping states",
    );
    refused(
        |d| d.clips[1].sync_markers = named(&[("left", 0.1), ("hop", 0.4)]),
        "different sync markers",
    );
    refused(|d| d.clips[0].name = "x".into(), "no imported clip");
    refused(
        |d| d.clips[0].events = named(&[("left", 1.0)]),
        "outside the clip",
    );
    refused(
        |d| d.clips.push(d.clips[0].clone()),
        "\"walk\" is defined twice",
    );
    refused(
        |d| d.blend_spaces[0].samples[1].at = vec![WALK_AT],
        "share a position",
    );
    refused(
        |d| d.blend_spaces[0].samples[0].at.push(0.0),
        "2 coordinates for 1 axes",
    );
    refused(
        |d| d.blend_spaces[0].samples[0].clip = "jab".into(),
        "mixes looping and non-looping",
    );
    refused(
        |d| d.blend_spaces[0].axes = vec!["armed".into()],
        "is not a float",
    );
    refused(|d| d.layers.truncate(1), "machines.arms: is not reached");
    refused(
        |d| d.layers[1].machine = "ground".into(),
        "used more than once",
    );
    refused(
        |d| d.machines[1].states[0].motion = MotionDef::Machine("main".into()),
        "used more than once",
    );
    refused(|d| d.layers[0].weight = 0.5, "the base layer");
    refused(
        |d| d.layers[1].mask[0].joint = "tail".into(),
        "unknown joint \"tail\"",
    );
    refused(
        |d| d.root_motion.as_mut().unwrap().joint = "hips".into(),
        "has a parent",
    );
    refused(
        |d| d.machines[1].states[0].speed = -1.0,
        "speed must be zero or more",
    );
    refused(
        |d| d.machines[1].transitions[1].ease = EaseDef::Bezier([0.5, -0.5, 0.5, 1.0]),
        "bezier y values",
    );
}

#[test]
fn a_clip_for_another_skeleton_is_refused() {
    let (def, mut clips) = everything();
    clips[0].tracks[0].joint_name = "tail".into();
    let message = AnimGraph::compile(&def, &skeleton(), &clips)
        .unwrap_err()
        .to_string();
    assert!(message.contains("'tail'"), "{message}");
}

#[test]
fn bad_files_are_refused_with_where_and_what() {
    let good = everything().0.to_json().unwrap();
    let message = |text: &str| GraphDef::from_json(text).unwrap_err().to_string();
    let changed = |from: &str, to: &str| {
        assert!(good.contains(from), "{from}");
        message(&good.replacen(from, to, 1))
    };
    let says = |got: String, wanted: &str| assert!(got.contains(wanted), "{got:?} / {wanted:?}");
    assert_eq!(
        GraphDef::from_json(&good.replacen("\"version\": 1", "\"version\": 2", 1)),
        Err(AnimError::UnsupportedVersion(2))
    );
    says(
        changed("\"animation-graph\"", "\"animation-clip\""),
        "\"format\" must be",
    );
    says(changed("\"looping\"", "\"loops\""), "unknown key \"loops\"");
    says(changed("\"entry\": ", "\"entrance\": "), "unknown key");
    says(
        changed("\"inertial\"", "\"smooth\""),
        "unknown blend \"smooth\"",
    );
    says(
        changed("\"trigger\"", "\"pulse\""),
        "unknown type \"pulse\"",
    );
    says(changed("\">\"", "\"=>\""), "unknown operator");
    says(
        changed("\"default\": 0.5", "\"default\": \"half\""),
        "expected a finite number",
    );
    says(message("{}"), "\"format\"");
    says(message("[1"), "");
    says(
        message(r#"{"format":"animation-graph","version":1,"layers":[{"name":"base"}]}"#),
        "graph.layers[0]: missing \"machine\"",
    );
    says(
        message(r#"{"format":"animation-graph","version":1,"layers":[],"layers":[]}"#),
        "layers",
    );
}

/// One scripted run: every output of every step.
fn scripted(graph: &Arc<AnimGraph>, other: Option<&mut Animator>) -> Vec<String> {
    let mut animator = Animator::new(graph.clone());
    let speed = graph.param("speed").unwrap();
    let jab = graph.param("jab").unwrap();
    let mut other = other;
    let mut random = Random(21);
    (0..600)
        .map(|step| {
            if step % 40 == 0 {
                animator.set_float(speed, random.next() * 5.0).unwrap();
            }
            if step % 97 == 50 {
                animator.set_trigger(jab).unwrap();
            }
            animator.update(1.0 / 60.0).unwrap();
            if let Some(other) = other.as_deref_mut() {
                other.set_float(speed, random_like(step)).unwrap();
                other.update(0.011).unwrap();
            }
            // Debug prints every bit of an f64.
            format!(
                "{:?}{:?}{:?}",
                animator.pose(),
                animator.root_motion(),
                animator.events()
            )
        })
        .collect()
}

fn random_like(step: u32) -> f64 {
    f64::from(step % 13) * 0.4
}

#[test]
fn the_same_script_gives_the_same_bits() {
    let (def, clips) = everything();
    let graph = AnimGraph::compile(&def, &skeleton(), &clips).unwrap();
    let reloaded = AnimGraph::compile(
        &GraphDef::from_json(&def.to_json().unwrap()).unwrap(),
        &skeleton(),
        &clips,
    )
    .unwrap();
    let first = scripted(&graph, None);
    let mut other = Animator::new(graph.clone());
    assert_eq!(first, scripted(&graph, Some(&mut other)));
    assert_eq!(first, scripted(&reloaded, None));
    // The script reaches the states it means to.
    assert!(first.iter().any(|s| s.contains("AnimEvent")));
}

#[test]
fn a_reset_character_behaves_like_a_new_one() {
    let (def, clips) = everything();
    let graph = AnimGraph::compile(&def, &skeleton(), &clips).unwrap();
    let speed = graph.param("speed").unwrap();
    let run = |a: &mut Animator| {
        a.set_float(speed, 3.0).unwrap();
        (0..90)
            .map(|_| {
                a.update(1.0 / 60.0).unwrap();
                format!("{:?}{:?}", a.pose(), a.events())
            })
            .collect::<Vec<_>>()
    };
    let mut a = Animator::new(graph.clone());
    let first = run(&mut a);
    a.reset();
    assert_eq!(first, run(&mut a));
}

#[test]
fn parameters_are_checked_and_smoothed() {
    let (def, clips) = everything();
    let graph = AnimGraph::compile(&def, &skeleton(), &clips).unwrap();
    let speed = graph.param("speed").unwrap();
    let jab = graph.param("jab").unwrap();
    let mut a = Animator::new(graph.clone());
    assert!(a.set_float(jab, 1.0).is_err());
    assert!(a.set_trigger(speed).is_err());
    assert!(a.set_float(speed, f64::NAN).is_err());
    assert!(a.update(-0.1).is_err());
    assert!(a.update(f64::INFINITY).is_err());
    // A critically damped spring at 3 Hz from 0 to 4, from rest.
    a.set_float(speed, 4.0).unwrap();
    a.update(0.1).unwrap();
    let w = std::f64::consts::TAU * 3.0;
    close(
        a.value(speed),
        4.0 * (1.0 - (1.0 + w * 0.1) * (-w * 0.1f64).exp()),
        1e-9,
    );
}
