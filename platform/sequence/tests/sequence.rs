//! Curves, files and whole sequences.

use std::sync::Arc;

use sequence::{
    Blend, ClipDef, Curve, CutDef, Ease, Ends, Fill, Handle, Happening, HoldDef, Key, LineDef,
    MarkDef, Moves, NoteDef, Past, Playhead, RoleDef, RoleTrack, Sequence, SequenceDef, ShotDef,
    SoundDef, Then, Track, ValueDef,
};

fn curve(keys: &[(f32, f32)]) -> Curve {
    Curve::new(
        keys.iter()
            .map(|&(at, value)| Key::new(at, value))
            .collect(),
    )
}

fn alone(def: SequenceDef) -> Sequence {
    Sequence::new(def, |name| Err(format!("no {name}"))).unwrap()
}

#[test]
fn smooth_curves_go_through_their_keys_without_corners_or_swings() {
    let keys = [
        (0.0, 1.0),
        (0.5, 1.2),
        (2.0, 5.0),
        (2.1, 5.0),
        (4.0, -3.0),
        (9.0, -2.0),
    ];
    let curve = curve(&keys);
    for (at, value) in keys {
        assert_eq!(curve.at(at.into()), Some(value));
    }
    assert_eq!((curve.at(-3.0), curve.at(99.0)), (Some(1.0), Some(-2.0)));
    let step = 1e-4;
    let mut before: Option<(f64, f64)> = None;
    for i in 1..90_000 {
        let time = f64::from(i) * step;
        let value = f64::from(curve.at(time).unwrap());
        let next = keys
            .iter()
            .position(|(at, _)| f64::from(*at) >= time)
            .unwrap();
        let (a, b) = (f64::from(keys[next - 1].1), f64::from(keys[next].1));
        assert!(
            value >= a.min(b) - 1e-5 && value <= a.max(b) + 1e-5,
            "{time}: {value}"
        );
        if let Some((old, slope)) = before {
            let now = (value - old) / step;
            assert!(
                (now - slope).abs() < 0.2 || i < 3,
                "a corner at {time}: {slope} {now}"
            );
            before = Some((value, now));
        } else {
            before = Some((value, 0.0));
        }
    }
}

#[test]
fn keys_go_on_as_they_say() {
    let key = |at, value, ease| Key { at, value, ease };
    let handle = |slope, reach| Handle { slope, reach };
    let free = |a, b| Ease::Free {
        arrive: a,
        leave: b,
    };
    let curve = Curve::new(vec![
        key(0.0, 1.0, Ease::Linear),
        key(1.0, 3.0, Ease::Hold),
        key(2.0, 0.0, free(handle(0.0, 0.5), handle(4.0, 1.0 / 3.0))),
        key(3.0, 0.0, free(handle(-4.0, 1.0 / 3.0), handle(0.0, 0.0))),
        key(4.0, 1.0, free(handle(0.0, 1.0), handle(0.0, 0.0))),
    ]);
    let at = |time| curve.at(time).unwrap();
    assert_eq!((at(0.25), at(1.0), at(1.999)), (1.5, 3.0, 3.0));
    // A hill of a cubic with these slopes is as high as an eighth of their difference.
    assert!((at(2.5) - 1.0).abs() < 1e-6, "{}", at(2.5));
    // Handles that reach further than usual bend the time, too. This one starts at once and
    // comes in long and flat: x = 3u²(1-u)·0 + ... = u³, y = 3u²(1-u) + u³.
    let time = 0.125_f64;
    let u = time.cbrt();
    let value = 3.0 * u * u * (1.0 - u) + u * u * u;
    assert!(
        (f64::from(at(3.0 + time)) - value).abs() < 1e-5,
        "{} {value}",
        at(3.0 + time)
    );
}

#[test]
fn curves_go_on_past_their_keys() {
    let mut line = curve(&[(1.0, 1.0), (2.0, 3.0), (3.0, 2.0)]);
    for (past, before, after) in [
        (Past::Stay, 1.0, 2.0),
        // The way from the first key to the second one, and from there to the last.
        (Past::On, -0.5, 1.25),
        (Past::Again, line.at(2.25).unwrap(), line.at(1.75).unwrap()),
        (
            Past::Further,
            line.at(2.25).unwrap() - 1.0,
            line.at(1.75).unwrap() + 1.0,
        ),
        (Past::Mirror, line.at(1.75).unwrap(), line.at(2.25).unwrap()),
    ] {
        line.1 = [past; 2];
        for (time, wanted) in [(0.25, before), (3.75, after)] {
            let is = line.at(time).unwrap();
            assert!((is - wanted).abs() < 1e-6, "{past:?} {time}: {is} {wanted}");
        }
        // Its keys are where they were.
        assert_eq!((line.at(1.0), line.at(3.0)), (Some(1.0), Some(2.0)));
        // Without a corner where it goes on.
        if past == Past::On {
            let slope = (line.at(3.0).unwrap() - line.at(2.999).unwrap()) / 0.001;
            assert!((slope + 1.0).abs() < 0.01, "{slope}");
        }
    }
    line.1 = [Past::Mirror; 2];
    line.0.truncate(1);
    assert_eq!(line.at(99.0), Some(1.0), "one key has nothing to repeat");
    line.0.clear();
    assert_eq!(line.at(99.0), None);
}

#[test]
fn a_key_can_be_added_without_changing_the_curve() {
    let handle = |slope, reach| Handle { slope, reach };
    let free = |arrive, leave| Ease::Free { arrive, leave };
    let mut before = curve(&[(0.0, 0.0), (1.0, 4.0), (3.0, 5.0), (4.0, -2.0), (6.0, 0.0)]);
    before.0[2].ease = free(handle(-1.0, 0.9), handle(6.0, 0.8));
    before.0[3].ease = Ease::Linear;
    let mut after = before.clone();
    // More than one in the same piece, too.
    for at in [0.3, 0.6, 1.0, 1.1, 2.9, 3.5, 3.75, 5.0, 7.0] {
        let place = after.add(at).unwrap();
        assert_eq!(after.0[place].at, at);
    }
    assert_eq!(after.0.len(), before.0.len() + 8);
    for i in -10..750 {
        let time = f64::from(i) * 0.01;
        let (a, b) = (before.at(time).unwrap(), after.at(time).unwrap());
        assert!((a - b).abs() < 2e-5, "{time}: {a} {b}");
    }
    // One that is linear still is, and only arrives by hand now.
    let four = after.0.iter().find(|key| key.at == 4.0).unwrap();
    assert!(matches!(
        four.ease,
        Ease::Into {
            then: Then::Linear,
            ..
        }
    ));
    let mut steps = curve(&[(0.0, 1.0), (1.0, 2.0)]);
    steps.0[0].ease = Ease::Hold;
    steps.add(0.5);
    assert_eq!((steps.at(0.9), steps.0[1].ease), (Some(1.0), Ease::Hold));
    assert_eq!(Curve::default().add(1.0), None);
}

#[test]
fn a_key_is_set_in_its_place() {
    let mut line = curve(&[(1.0, 5.0)]);
    line.0[0].ease = Ease::Linear;
    line.set(3.0, 7.0);
    line.set(0.0, 1.0);
    line.set(1.0, 4.0);
    let times: Vec<(f32, f32)> = line.0.iter().map(|key| (key.at, key.value)).collect();
    assert_eq!(times, [(0.0, 1.0), (1.0, 4.0), (3.0, 7.0)]);
    assert_eq!((line.0[1].ease, line.end()), (Ease::Linear, 3.0));
}

/// Has something of everything.
fn full() -> SequenceDef {
    let guard = RoleDef {
        name: "Guard".into(),
        spawn: Some("guard".into()),
        moves: Moves {
            position: [
                curve(&[(0.0, 0.0), (4.0, 8.0)]),
                Curve::constant(0.9),
                Curve::default(),
            ],
            turn: [
                Curve::default(),
                curve(&[(1.0, 0.0), (2.0, 540.0)]),
                Curve::default(),
            ],
            size: Default::default(),
        },
        holds: vec![HoldDef {
            at: 5.0,
            length: Some(1.5),
            to: "Camera".into(),
            joint: Some("hand.r".into()),
        }],
        clips: vec![
            ClipDef {
                length: 3.0,
                clip: "walk".into(),
                looping: true,
                blend_in: 0.5,
                ..ClipDef::default()
            },
            ClipDef {
                at: 2.0,
                length: 4.0,
                clip: "wave".into(),
                file: Some("moves".into()),
                start: 0.25,
                speed: 1.5,
                blend_out: 1.0,
                ..ClipDef::default()
            },
        ],
        values: vec![ValueDef {
            of: "light.color".into(),
            parts: vec![
                Curve::constant(1.0),
                curve(&[(0.0, 0.0), (10.0, 1.0)]),
                Curve::constant(0.5),
            ],
            ..ValueDef::default()
        }],
        locked: vec![RoleTrack::Clips],
        folder: "Castle/Gate".into(),
        color: Some([0.5, 0.0, 1.0]),
        ..RoleDef::default()
    };
    let mut camera = RoleDef {
        name: "Camera".into(),
        ..RoleDef::default()
    };
    let handle = |slope, reach| Handle { slope, reach };
    camera.moves.position[2] = Curve::new(vec![
        Key {
            at: 0.5,
            value: -1.25,
            ease: Ease::Hold,
        },
        Key {
            at: 1.0,
            value: 2.0,
            ease: Ease::Linear,
        },
        Key {
            at: 1.5,
            value: 0.5,
            ease: Ease::Into {
                arrive: handle(-1.5, 0.25),
                then: Then::Linear,
            },
        },
        Key {
            at: 2.0,
            value: 0.1,
            ease: Ease::Free {
                arrive: handle(-0.5, 0.25),
                leave: handle(3.0, 0.75),
            },
        },
    ]);
    SequenceDef {
        length: 12.5,
        frames: 23.976,
        ends: Ends::Stay,
        roles: vec![guard, camera],
        cuts: vec![
            CutDef {
                at: 0.0,
                camera: Some("Camera".into()),
                blend: 0.0,
            },
            CutDef {
                at: 11.0,
                camera: None,
                blend: 1.0,
            },
        ],
        sounds: vec![SoundDef {
            at: 1.0,
            sound: "steps".into(),
            event: Some("stone".into()),
            from: Some("Guard".into()),
            start: 0.75,
            volume: 0.5,
            length: Some(2.0),
            fade: 0.25,
        }],
        marks: vec![
            MarkDef {
                at: 0.0,
                name: "begin".into(),
                ..MarkDef::default()
            },
            MarkDef {
                at: 8.0,
                name: "open".into(),
                to: Some("Guard".into()),
                always: true,
            },
        ],
        lines: vec![LineDef {
            at: 3.0,
            length: 2.0,
            who: Some("Guard".into()),
            text: "Halt! \"Who\"?".into(),
        }],
        shots: Vec::new(),
        fade: curve(&[(0.0, 1.0), (1.0, 0.0)]),
        fade_color: [0.1, 0.0, 0.2],
        bars: Curve::constant(0.24),
        off: vec![],
        locked: vec![Track::Sounds],
        notes: vec![NoteDef {
            at: 6.0,
            text: "Longer?".into(),
            color: Some([1.0, 0.5, 0.0]),
        }],
    }
}

#[test]
fn a_file_brings_back_the_same_sequence() {
    let full = full();
    let text = full.to_json().unwrap();
    assert_eq!(SequenceDef::from_json(&text).unwrap(), full, "{text}");
    // The usual is left out.
    let short = SequenceDef {
        length: 3.0,
        ..SequenceDef::default()
    }
    .to_json()
    .unwrap();
    let words: String = short.split_whitespace().collect();
    assert_eq!(words, r#"{"format":"sequence","length":3,"version":1}"#);
}

/// Files from before curves could go on past their keys, and keys arrive by a handle.
#[test]
fn curves_of_older_files_stay_where_they_end() {
    let text = r#"{ "format": "sequence", "version": 1, "length": 3, "bars": 0.2,
        "fade": [[0.5, 1], [1, 0, "linear"], [2, 0.4, "hold"], [2.5, 1, [0, 0.3, 1, 0.3]]],
        "roles": [{ "name": "A", "position": [[[1, 2], [2, 4]], null, 3] }] }"#;
    let def = SequenceDef::from_json(text).unwrap();
    let position = &def.roles[0].moves.position;
    let all = [
        &def.bars,
        &def.fade,
        &position[0],
        &position[1],
        &position[2],
    ];
    assert!(all.iter().all(|curve| curve.1 == [Past::Stay; 2]));
    assert_eq!((def.fade.at(0.0), def.fade.at(9.0)), (Some(1.0), Some(1.0)));
    assert_eq!(
        (position[0].at(0.0), position[0].at(3.0)),
        (Some(2.0), Some(4.0))
    );
    assert_eq!(
        (position[1].at(1.0), position[2].at(1.0)),
        (None, Some(3.0))
    );
    let eases: Vec<Ease> = def.fade.0.iter().map(|key| key.ease).collect();
    let handle = |slope| Handle { slope, reach: 0.3 };
    let free = Ease::Free {
        arrive: handle(0.0),
        leave: handle(1.0),
    };
    assert_eq!(eases, [Ease::Smooth, Ease::Linear, Ease::Hold, free]);
    // It is written as it was.
    let words = |text: &str| text.split_whitespace().collect::<String>();
    let written = words(&def.to_json().unwrap());
    for part in [
        "[0.5,1]",
        "[1,0,\"linear\"]",
        "[2,0.4,\"hold\"]",
        "[2.5,1,[0,0.3,1,0.3]]",
    ] {
        assert!(written.contains(part), "{part} in {written}");
    }
    assert!(!written.contains("before") && !written.contains("after"));
}

#[test]
fn a_line_can_be_a_text_of_the_languages() {
    let line =
        r#"{ "at": 1, "length": 2, "text": { "key": "guard.halt" }, "who": { "key": "guard" } }"#;
    let json =
        format!(r#"{{ "format": "sequence", "version": 1, "length": 4, "lines": [{line}] }}"#);
    let def = SequenceDef::from_json(&json).unwrap();
    let values = std::collections::BTreeMap::new();
    let live = |key| words::live(key, &values);
    assert_eq!(def.lines[0].text, live("guard.halt"));
    assert_eq!(def.lines[0].who, Some(live("guard")));
    let written = def.to_json().unwrap();
    assert!(written.contains(r#""key": "guard.halt""#), "{written}");
    assert_eq!(SequenceDef::from_json(&written).unwrap(), def);
    // Whoever shows it gets it as it is.
    let play = alone(def);
    assert_eq!(play.lines(2.0)[0].text, live("guard.halt"));
    let wrong = json.replace("guard.halt", "guard halt");
    let error = SequenceDef::from_json(&wrong).unwrap_err();
    assert!(error.contains("a key cannot be `guard halt`"), "{error}");
}

#[test]
fn a_wrong_file_says_what_and_where() {
    let file = |rest: &str| format!(r#"{{"format":"sequence","version":1,"length":10{rest}}}"#);
    for (text, why) in [
        (
            r#"{"format":"particle-effect"}"#.to_owned(),
            "not a sequence",
        ),
        (
            r#"{"format":"sequence","version":2,"length":1}"#.to_owned(),
            "version 2",
        ),
        (file("").replace("10", "0"), "lasts 0 s"),
        (file(r#","frames":0"#), "0 frames a second"),
        (file(r#","off":["fade","fade"]"#), "twice in what is off"),
        (file(r#","locked":["roles"]"#), "needs one of cuts"),
        (
            file(r#","bars":{"keys":[[0,1]],"after":"never"}"#),
            "needs one of stay on again",
        ),
        (
            file(r#","notes":[{"at":0,"text":"x","color":[2,0,0]}]"#),
            "colour of a note",
        ),
        (file(r#","rolls":[]"#), "no field called `rolls`"),
        (
            file(r#","roles":[{"name":"A"},{"name":"A"}]"#),
            "two roles called `A`",
        ),
        (
            file(r#","roles":[{"name":"A","position":[1,[[0,1],[0,2]],1]}]"#),
            "role `A`: position y has keys",
        ),
        (
            file(r#","roles":[{"name":"A","turn":[1,[[0,1,"round"]],1]}]"#),
            "`roles`: number 1: `turn`: number 2",
        ),
        (
            file(r#","roles":[{"name":"A","holds":[{"at":1,"to":"A"}]}]"#),
            "hold on to itself",
        ),
        (
            file(r#","cuts":[{"at":1,"camera":"B"}]"#),
            "names the role `B`",
        ),
        (
            file(r#","cuts":[{"at":2},{"at":1}]"#),
            "order of their times",
        ),
        (
            file(r#","marks":[{"at":-1,"name":"x"}]"#),
            "mark `x` is at -1 s",
        ),
        (
            file(
                r#","shots":[{"at":0,"length":2,"sequence":"a"},{"at":1,"length":2,"sequence":"b"}]"#,
            ),
            "`b` begins before",
        ),
    ] {
        let error = SequenceDef::from_json(&text).unwrap_err();
        assert!(error.contains(why), "{error} should say {why}");
    }
}

#[test]
fn everybody_is_where_the_curves_say_at_any_time() {
    let play = alone(full());
    assert_eq!(play.roles(), ["Guard", "Camera"]);
    assert_eq!(
        (play.spawns("Guard"), play.spawns("Camera")),
        (Some("guard"), None)
    );
    let guard = play.part("Guard", 2.0);
    assert_eq!(guard.position, [Some(4.0), Some(0.9), None]);
    // More than a whole turn is no problem.
    assert_eq!(guard.turn, [None, Some(540.0), None]);
    // It leaves and arrives softly: 3 · 0.2² - 2 · 0.2³.
    let [(name, color)] = &*guard.values else {
        panic!("{:?}", guard.values);
    };
    assert_eq!((*name, color[0], color[2]), ("light.color", 1.0, 0.5));
    assert!((color[1] - 0.104).abs() < 1e-6, "{color:?}");
    assert_eq!(play.part("Nobody", 2.0), Default::default());

    let held = |time| play.part("Guard", time).held;
    assert_eq!((held(4.99), held(6.5)), (None, None));
    let held = held(5.0).unwrap();
    assert_eq!((held.to, held.joint), ("Camera", Some("hand.r")));
}

#[test]
fn clips_go_over_into_each_other() {
    let play = alone(full());
    let clips = |time| {
        let clips = play.part("Guard", time).clips.into_iter();
        clips
            .map(|c| (c.clip.to_owned(), c.time, c.weight))
            .collect::<Vec<_>>()
    };
    assert_eq!(clips(0.0), [("walk".to_owned(), 0.0, 0.0)]);
    assert_eq!(clips(1.0), [("walk".to_owned(), 1.0, 1.0)]);
    for i in 0..10 {
        let time = 2.0 + f64::from(i) * 0.1;
        let now = clips(time);
        assert_eq!(now.len(), 2);
        assert!((now[0].2 + now[1].2 - 1.0).abs() < 1e-5, "{now:?}");
        assert!((now[1].1 - (0.25 + (time - 2.0) * 1.5)).abs() < 1e-9);
    }
    assert_eq!(clips(5.0)[0].2, 1.0);
    let half = clips(5.5)[0].2;
    assert!((half - 0.5).abs() < 1e-6, "{half}");
    assert_eq!(clips(6.0), []);
}

#[test]
fn a_clip_can_fill_the_time_around_it() {
    let clip = |name: &str, at, before, after| ClipDef {
        at,
        length: 2.0,
        clip: name.into(),
        start: 1.0,
        before,
        after,
        ..ClipDef::default()
    };
    let play = |clips: Vec<ClipDef>| {
        let role = RoleDef {
            name: "Guard".into(),
            clips,
            ..RoleDef::default()
        };
        let def = SequenceDef {
            length: 12.0,
            roles: vec![role],
            ..SequenceDef::default()
        };
        let text = def.to_json().unwrap();
        assert_eq!(SequenceDef::from_json(&text).unwrap(), def);
        alone(def)
    };
    fn at(play: &Sequence, time: f64) -> Vec<(String, f64, f32)> {
        let clips = play.part("Guard", time).clips.into_iter();
        clips
            .map(|c| (c.clip.to_owned(), c.time, c.weight))
            .collect()
    }
    let only = |name: &str, time| vec![(name.to_owned(), time, 1.0)];

    // One that stays, and one that comes from before the beginning.
    let mut one = clip("walk", 2.0, Fill::On, Fill::Stay);
    let mut two = clip("wave", 6.0, Fill::Nothing, Fill::On);
    let play_both = play(vec![one.clone(), two.clone()]);
    assert_eq!(at(&play_both, 0.5), only("walk", -0.5));
    assert_eq!(at(&play_both, 3.0), only("walk", 2.0));
    assert_eq!(at(&play_both, 5.0), only("walk", 3.0));
    assert_eq!(at(&play_both, 6.0), only("wave", 1.0));
    assert_eq!(at(&play_both, 11.0), only("wave", 6.0));

    // It goes over into the next one, in the way of that one.
    for (blend, share) in [
        (Blend::Soft, 0.15625),
        (Blend::Even, 0.25),
        (Blend::Early, 0.4375),
        (Blend::Late, 0.0625),
    ] {
        (two.blend, two.blend_in) = (blend, 1.0);
        let now = at(&play(vec![one.clone(), two.clone()]), 6.25);
        assert_eq!(
            now,
            [
                ("walk".to_owned(), 3.0, 1.0 - share),
                ("wave".to_owned(), 1.25, share)
            ]
        );
    }

    // The second fills the time between them, from where the first gives back.
    one.after = Fill::Nothing;
    one.blend_out = 0.5;
    two = clip("wave", 6.0, Fill::Stay, Fill::Nothing);
    two.blend = Blend::Even;
    let play = play(vec![one, two]);
    let half = [
        ("walk".to_owned(), 2.75, 0.5),
        ("wave".to_owned(), 1.0, 0.5),
    ];
    assert_eq!(at(&play, 3.75), half);
    assert_eq!(at(&play, 5.0), only("wave", 1.0));
    assert_eq!(at(&play, 7.0), only("wave", 2.0));
    assert_eq!(at(&play, 8.5), []);
}

#[test]
fn the_view_cuts_and_goes_over() {
    let play = alone(full());
    let view = |time| play.view(time).unwrap();
    assert_eq!((view(3.0).camera, view(3.0).from), (Some("Camera"), None));
    let half = view(11.5);
    assert_eq!(
        (half.camera, half.from),
        (None, Some((Some("Camera"), 0.5)))
    );
    assert_eq!(view(12.0).from, None);
    let (cover, color) = play.fade(0.5);
    assert!((cover - 0.5).abs() < 1e-6 && color == [0.1, 0.0, 0.2]);
    assert_eq!(
        (play.bars(1.0), play.lines(3.5).len(), play.lines(5.0).len()),
        (0.24, 1, 0)
    );
    assert_eq!(alone(SequenceDef::default()).view(1.0), None);
}

#[test]
fn what_is_off_is_left_out() {
    let mut def = full();
    def.off = vec![Track::Cuts, Track::Marks, Track::Lines, Track::Bars];
    def.roles[0].off = vec![RoleTrack::Position, RoleTrack::Clips];
    def.roles[1].off = vec![RoleTrack::All];
    let text = def.to_json().unwrap();
    let play = alone(SequenceDef::from_json(&text).unwrap());
    let guard = play.part("Guard", 5.5);
    assert_eq!((guard.position, guard.clips.len()), ([None; 3], 0));
    assert!(guard.turn[1].is_some() && guard.held.is_some() && guard.values.len() == 1);
    assert_eq!(play.part("Camera", 1.0), Default::default());
    assert_eq!((play.view(3.0), play.bars(1.0)), (None, 0.0));
    assert_eq!(play.lines(3.5).len(), 0);
    assert_eq!(names(&play.between(0.0, 12.5, true)), ["steps 1.00"]);
    // The role is still there for whoever plays it.
    assert_eq!(play.roles(), ["Guard", "Camera"]);
    def.roles[0].values[0].off = true;
    assert_eq!(alone(def).part("Guard", 5.5).values, []);
}

fn names(found: &[(f64, Happening<'_>)]) -> Vec<String> {
    let name = |(time, what): &(f64, Happening<'_>)| match what {
        Happening::Mark(mark) => format!("{} {time:.2}", mark.name),
        Happening::Sound(sound) => format!("{} {time:.2}", sound.sound),
    };
    found.iter().map(name).collect()
}

#[test]
fn everything_happens_once_however_long_the_steps_are() {
    let play = alone(full());
    for steps in [1, 7, 750, 5000] {
        let mut head = Playhead::new(0.0, 1.0);
        let mut found = Vec::new();
        let mut over = 0;
        for _ in 0..steps + 1 {
            let (ways, end) = head.step(12.5 / f64::from(steps), play.length(), Ends::Stay);
            for (from, to, first) in ways {
                found.extend(names(&play.between(from, to, first)));
            }
            over += usize::from(end);
        }
        assert_eq!(found, ["begin 0.00", "steps 1.00", "open 8.00"], "{steps}");
        assert!(over >= 1 && head.time == 12.5);
    }
    assert_eq!(play.between(9.0, 0.0, true), []);
}

#[test]
fn what_begins_with_a_step_begins_in_it() {
    let mut def = SequenceDef {
        length: 4.0,
        ..SequenceDef::default()
    };
    let at = |step: u16| f32::from(step) / 60.0;
    def.marks = (0..=240)
        .map(|step| MarkDef {
            at: at(step),
            name: "tick".into(),
            ..MarkDef::default()
        })
        .collect();
    def.cuts = (0..120)
        .map(|cut| CutDef {
            at: at(cut * 2),
            camera: Some(format!("Camera {cut}")),
            blend: 0.0,
        })
        .collect();
    let hand = RoleDef {
        name: "Hand".into(),
        ..RoleDef::default()
    };
    let sword = RoleDef {
        name: "Sword".into(),
        holds: (0..60)
            .map(|hold| HoldDef {
                at: at(hold * 4),
                length: Some(at(2)),
                to: "Hand".into(),
                joint: None,
            })
            .collect(),
        ..RoleDef::default()
    };
    def.roles = vec![hand, sword];
    def.roles.extend((0..120).map(|camera| RoleDef {
        name: format!("Camera {camera}"),
        ..RoleDef::default()
    }));
    let play = alone(def);
    let mut head = Playhead::new(0.0, 1.0);
    for step in 1..240_u16 {
        let (ways, _) = head.step(1.0 / 60.0, play.length(), Ends::Stay);
        let marks: usize = (ways.iter())
            .map(|&(from, to, first)| play.between(from, to, first).len())
            .sum();
        assert_eq!(marks, if step == 1 { 2 } else { 1 }, "step {step}");
        let camera = format!("Camera {}", step / 2);
        assert_eq!(play.view(head.time).unwrap().camera, Some(&*camera));
        let held = play.part("Sword", head.time).held.is_some();
        assert_eq!(held, step % 4 < 2, "step {step}");
    }
}

#[test]
fn it_goes_round_and_backwards() {
    let mut head = Playhead::new(0.0, 2.0);
    let mut rounds = 0;
    for _ in 0..600 {
        let (ways, over) = head.step(1.0 / 60.0, 3.0, Ends::Again);
        rounds += ways.len() - 1;
        assert!(!over);
        let mut ways = ways.iter();
        assert!(ways.all(|(from, to, _)| from <= to && *to <= 3.0));
    }
    // 20 seconds in rounds of 3.
    assert!(
        rounds == 6 && (head.time - 2.0).abs() < 1e-6,
        "{rounds} {}",
        head.time
    );
    head.speed = -1.0;
    let (ways, over) = head.step(5.0, 3.0, Ends::Back);
    assert!(over && head.time == 0.0 && ways.len() == 1);
}

#[test]
fn shots_play_inside_and_the_outer_one_has_the_last_word() {
    let inner = Arc::new(alone(full()));
    let mut boss = RoleDef {
        name: "Guard".into(),
        ..RoleDef::default()
    };
    boss.moves.position[1] = Curve::constant(5.0);
    let shot = |at, length, start, speed| ShotDef {
        at,
        length,
        sequence: "in".into(),
        start,
        speed,
    };
    let def = SequenceDef {
        length: 6.0,
        roles: vec![boss],
        shots: vec![shot(1.0, 2.0, 0.0, 2.0), shot(3.0, 3.0, 7.0, 1.0)],
        ..SequenceDef::default()
    };
    let outer = Sequence::new(def.clone(), |name| {
        assert_eq!(name, "in");
        Ok(inner.clone())
    })
    .unwrap();
    assert_eq!(outer.roles(), ["Guard", "Camera"]);
    // Twice as fast, and higher.
    let guard = outer.part("Guard", 2.0);
    assert_eq!(guard.position, [Some(4.0), Some(5.0), None]);
    assert_eq!(outer.part("Guard", 0.5).position, [None, Some(5.0), None]);
    assert_eq!(
        (outer.view(0.5), outer.view(2.0).unwrap().camera),
        (None, Some("Camera"))
    );
    assert_eq!(outer.spawns("Guard"), Some("guard"));
    let all = names(&outer.between(0.0, 6.0, true));
    assert_eq!(all, ["begin 1.00", "steps 1.50", "open 4.00"]);
    let mut steps = Vec::new();
    let mut head = Playhead::new(0.0, 1.0);
    for _ in 0..361 {
        for (from, to, first) in head.step(1.0 / 60.0, 6.0, Ends::Stay).0 {
            steps.extend(names(&outer.between(from, to, first)));
        }
    }
    assert_eq!(steps, all);

    let error = Sequence::new(def.clone(), |_| Err("it is not there".to_owned())).unwrap_err();
    assert_eq!(error, "the shot `in`: it is not there");
    let mut wrong = def;
    wrong.cuts.push(CutDef {
        at: 0.0,
        camera: Some("Drone".into()),
        blend: 0.0,
    });
    let error = Sequence::new(wrong, |_| Ok(inner.clone())).unwrap_err();
    assert!(error.contains("no role `Drone`"), "{error}");
}

/// The example of the documentation.
#[test]
fn the_documented_file_is_a_sequence() {
    let text = include_str!("../docs/SEQUENCES.md");
    let (_, example) = text.split_once("```json\n").unwrap();
    let (example, _) = example.split_once("```").unwrap();
    let play = alone(SequenceDef::from_json(example).unwrap());
    let guard = play.part("Guard", 5.0);
    assert_eq!(guard.position, [Some(0.0), None, Some(-2.0)]);
    assert_eq!(guard.turn[1], Some(180.0));
    assert_eq!(guard.clips.len(), 2);
    let (_, longer) = text.split_once("{ \"keys\"").unwrap();
    let (longer, _) = longer.split_once("\n").unwrap();
    let file = format!(r#"{{"format":"sequence","version":1,"length":9,"fade":{{"keys"{longer}}}"#);
    let play = alone(SequenceDef::from_json(&file).unwrap());
    let (first, again) = (play.fade(0.05).0, play.fade(3.05).0);
    assert!(
        (first - again).abs() < 1e-5 && first > 0.9,
        "{first} {again}"
    );
    assert_eq!(play.fade(0.55).0, 0.0);
}

#[test]
fn a_jump_is_told_from_a_quick_way() {
    let mut role = RoleDef {
        name: "Camera".into(),
        ..RoleDef::default()
    };
    let key = |at, value, ease| Key { at, value, ease };
    role.moves.position[0] = Curve::new(vec![
        key(0.0, 0.0, Ease::Hold),
        key(1.0, 5.0, Ease::Linear),
        key(1.01, 50.0, Ease::Hold),
        key(2.0, 50.0, Ease::Hold),
    ]);
    let inner = Arc::new(alone(SequenceDef {
        length: 4.0,
        roles: vec![role],
        ..SequenceDef::default()
    }));
    let jumps = |from, to| inner.jumps("Camera", from, to);
    assert!(jumps(0.99, 1.0) && jumps(1.0, 0.99) && !jumps(1.0, 1.1));
    // It stays at the same value there.
    assert!(!jumps(1.5, 2.5) && !inner.jumps("Guard", 0.0, 4.0));

    let shot = |at, start| ShotDef {
        at,
        length: 2.0,
        sequence: "in".into(),
        start,
        speed: 1.0,
    };
    let outer = SequenceDef {
        length: 6.0,
        shots: vec![shot(0.0, 0.0), shot(2.0, 1.5)],
        ..SequenceDef::default()
    };
    let outer = Sequence::new(outer, |_| Ok(inner.clone())).unwrap();
    assert!(outer.jumps("Camera", 0.99, 1.01) && outer.jumps("Camera", 1.99, 2.01));
    assert!(!outer.jumps("Camera", 2.5, 3.0) && !outer.jumps("Guard", 1.9, 2.1));
}

#[test]
fn what_repeats_jumps_again() {
    let key = |at, value, ease| Key { at, value, ease };
    let keys = vec![
        key(1.0, 0.0, Ease::Hold),
        key(2.0, 5.0, Ease::Linear),
        key(3.0, 6.0, Ease::Linear),
    ];
    let mut curve = Curve::new(keys);
    assert!(!curve.jumps(3.9, 4.1));
    // At 4 its second key comes again, and at 5 its first one.
    curve.1 = [Past::Again; 2];
    assert!(curve.jumps(3.9, 4.1) && curve.jumps(4.9, 5.1) && curve.jumps(-0.1, 0.1));
    assert!(!curve.jumps(4.2, 4.8) && !curve.jumps(-0.9, -0.1) && curve.jumps(3.5, 9.0));
    // There and back it is at the same place when it turns.
    curve.1 = [Past::Mirror; 2];
    assert!(!curve.jumps(2.9, 3.1) && !curve.jumps(4.9, 5.1) && curve.jumps(3.9, 4.1));
    assert!(curve.jumps(5.9, 6.1));
}

#[test]
fn it_knows_since_when_somebody_holds_on() {
    let hold = |at, length, to: &str| HoldDef {
        at,
        length,
        to: to.into(),
        joint: None,
    };
    let role = |name: &str, holds| RoleDef {
        name: name.into(),
        holds,
        ..RoleDef::default()
    };
    let inner = SequenceDef {
        length: 8.0,
        roles: vec![
            role("Hand", vec![]),
            role("Belt", vec![]),
            role(
                "Sword",
                vec![
                    hold(1.0, Some(1.0), "Hand"),
                    // Nothing changes hands here.
                    hold(2.0, Some(1.0), "Hand"),
                    hold(3.0, Some(1.0), "Belt"),
                    hold(6.0, None, "Hand"),
                ],
            ),
        ],
        ..SequenceDef::default()
    };
    let inner = alone(inner);
    let since = |time| inner.tied_since("Sword", time);
    let times = [0.5, 1.0, 2.5, 3.0, 3.9, 4.0, 5.0, 6.0, 8.0];
    let known = [None, Some(1.0), Some(1.0), Some(3.0), Some(3.0)];
    assert_eq!(
        times[..5].iter().map(|t| since(*t)).collect::<Vec<_>>(),
        known
    );
    assert_eq!(
        times[5..].iter().map(|t| since(*t)).collect::<Vec<_>>(),
        [Some(4.0), Some(4.0), Some(6.0), Some(6.0)]
    );
    assert_eq!(inner.tied_since("Hand", 5.0), None);
    assert_eq!(inner.tied_since("Nobody", 5.0), None);

    // In a shot that begins in the middle of a hold, at twice the speed.
    let inner = Arc::new(inner);
    let outer = SequenceDef {
        length: 10.0,
        shots: vec![ShotDef {
            at: 4.0,
            length: 3.0,
            sequence: "in".into(),
            start: 1.5,
            speed: 2.0,
        }],
        ..SequenceDef::default()
    };
    let outer = Sequence::new(outer, |_| Ok(inner.clone())).unwrap();
    let since = |time| outer.tied_since("Sword", time);
    assert_eq!(since(3.9), None);
    assert_eq!(since(4.5), Some(4.0), "it holds on from the first moment");
    assert_eq!(since(5.0), Some(4.75), "the belt has it at 3 s of the shot");
    assert_eq!(since(6.0), Some(5.25));
    assert_eq!(since(6.5), Some(6.25));
    assert_eq!(
        since(8.0),
        Some(7.0),
        "the hand lets go when the shot is over"
    );
}

#[test]
fn it_says_which_sounds_go_on_at_a_time() {
    let sound = |at, length, name: &str| SoundDef {
        at,
        length,
        sound: name.into(),
        ..SoundDef::default()
    };
    let inner = Arc::new(alone(SequenceDef {
        length: 6.0,
        sounds: vec![
            sound(0.5, None, "early"),
            sound(3.0, Some(2.0), "steps"),
            sound(5.0, None, "late"),
        ],
        ..SequenceDef::default()
    }));
    let outer = SequenceDef {
        length: 20.0,
        sounds: vec![sound(1.0, Some(4.0), "wind"), sound(2.0, None, "music")],
        shots: vec![ShotDef {
            at: 10.0,
            length: 2.0,
            sequence: "in".into(),
            start: 1.0,
            speed: 2.0,
        }],
        ..SequenceDef::default()
    };
    let outer = Sequence::new(outer, |_| Ok(inner.clone())).unwrap();
    let heard = |time| -> Vec<(String, f64, Vec<usize>)> {
        let heard = outer.heard_at(time).into_iter();
        heard
            .map(|now| (now.sound.sound.clone(), now.began, now.which))
            .collect()
    };
    let (wind, music) = (
        ("wind".to_owned(), 1.0, vec![0]),
        ("music".to_owned(), 2.0, vec![1]),
    );
    assert_eq!(heard(0.9), []);
    assert_eq!(heard(1.0), std::slice::from_ref(&wind));
    assert_eq!(heard(4.9), [wind, music.clone()]);
    assert_eq!(
        heard(5.0),
        std::slice::from_ref(&music),
        "the end does not belong to it"
    );
    // What began before the shot does is not heard, nor what comes after it.
    let steps = ("steps".to_owned(), 11.0, vec![0, 1]);
    assert_eq!(heard(10.9), std::slice::from_ref(&music));
    assert_eq!(heard(11.5), [music, steps]);
    assert!(heard(12.5).iter().all(|(name, ..)| name != "late"));
}
