use sequence::ValueDef;

use super::*;
use crate::time::Shown;

const CLOCK: Clock = Clock {
    rate: 10.0,
    shown: Shown::Timecode,
};
const X: CurveId = CurveId::Move { role: 0, which: 0 };

fn clip(name: &str, at: f32, length: f32) -> ClipDef {
    ClipDef {
        at,
        length,
        clip: name.to_owned(),
        ..ClipDef::default()
    }
}

fn film() -> Film {
    let mut film = Film::default();
    for name in ["Guard", "Camera", "Door"] {
        film.roles.push(Arc::new(RoleDef {
            name: name.to_owned(),
            ..RoleDef::default()
        }));
    }
    let guard = film.role_mut(0).unwrap();
    guard.clips = vec![clip("walk", 0.0, 2.0), clip("wave", 2.0, 1.0)];
    guard.moves.position[0] = Curve::new(
        [(0.0, 0.0), (1.0, 2.0), (2.0, 4.0)]
            .map(|(at, v)| Key::new(at, v))
            .to_vec(),
    );
    guard.holds.push(HoldDef {
        at: 3.0,
        length: None,
        to: "Door".to_owned(),
        joint: None,
    });
    film.own.cuts = vec![
        CutDef {
            at: 0.0,
            camera: Some("Camera".to_owned()),
            blend: 0.0,
        },
        CutDef {
            at: 4.0,
            camera: None,
            blend: 0.5,
        },
    ];
    film
}

fn check(film: &Film) {
    assert_eq!(film.def().check(), Ok(()));
}

fn item(kind: Kind, role: usize, at: usize) -> Item {
    Item { kind, role, at }
}

fn no_end(_: Item) -> Option<f64> {
    None
}

fn times(film: &Film, id: CurveId) -> Vec<f32> {
    film.curve(id).unwrap().0.iter().map(|key| key.at).collect()
}

fn values(film: &Film, id: CurveId) -> Vec<f32> {
    film.curve(id)
        .unwrap()
        .0
        .iter()
        .map(|key| key.value)
        .collect()
}

fn keys(id: CurveId, places: &[usize]) -> Chosen {
    let mut chosen = Chosen::default();
    chosen.keys.set(id, places.to_vec());
    chosen
}

#[test]
fn things_change_places_and_stay_chosen() {
    let mut film = film();
    let walk = Chosen::item(item(Kind::Clip, 0, 0));
    let now = shift(&mut film, &walk, CLOCK, 2.53);
    // On a tenth of a second or as it is: 2.53 is not near a frame.
    assert_eq!(now, Chosen::item(item(Kind::Clip, 0, 1)));
    assert!((film.roles[0].clips[1].at - 2.53).abs() < 1e-5);
    check(&film);
    // Nothing begins before the beginning.
    let now = shift(&mut film, &now, CLOCK, -9.0);
    assert_eq!(
        (film.at(*now.items.first().unwrap()), now.items.len()),
        (Some(0.0), 1)
    );
}

#[test]
fn a_key_that_meets_another_takes_its_place() {
    let mut film = film();
    let now = shift(&mut film, &keys(X, &[0]), CLOCK, 1.0);
    assert_eq!(
        (times(&film, X), values(&film, X)),
        (vec![1.0, 2.0], vec![0.0, 4.0])
    );
    assert_eq!(now, keys(X, &[0]));
    // Together they keep apart.
    let now = shift(&mut film, &keys(X, &[0, 1]), CLOCK, 0.5);
    assert_eq!((times(&film, X), now), (vec![1.5, 2.5], keys(X, &[0, 1])));
    check(&film);
}

#[test]
fn stretching_keeps_the_shape() {
    let mut film = film();
    let all = keys(X, &[0, 1, 2]);
    let hand = |film: &mut Film| set_way(film, &all.keys, Way::Hand);
    hand(&mut film);
    let before = film.curve(X).unwrap().clone();
    let now = stretch(&mut film, &all, CLOCK, 0.0, 2.0);
    let after = film.curve(X).unwrap();
    for step in 0..=20 {
        let time = f64::from(step) * 0.1;
        let (a, b) = (before.at(time).unwrap(), after.at(time * 2.0).unwrap());
        assert!((a - b).abs() < 1e-4, "{a} {b} at {time}");
    }
    reshape(&mut film, &now.keys, -1.0, 4.0);
    assert_eq!(values(&film, X), [4.0, 2.0, 0.0]);
    check(&film);
}

#[test]
fn an_end_moves_and_what_plays_stays() {
    let mut film = film();
    let walk = Chosen::item(item(Kind::Clip, 0, 0));
    trim(&mut film, &walk, CLOCK, Side::Start, |at| at + 0.5, no_end);
    let first = &film.roles[0].clips[0];
    assert_eq!((first.at, first.length, first.start), (0.5, 1.5, 0.5));
    // There is nothing before the beginning of the clip.
    trim(&mut film, &walk, CLOCK, Side::Start, |_| -3.0, no_end);
    let first = &film.roles[0].clips[0];
    assert_eq!((first.at, first.length, first.start), (0.0, 2.0, 0.0));
    // At least a frame is left.
    trim(&mut film, &walk, CLOCK, Side::End, |_| -3.0, no_end);
    assert!((film.roles[0].clips[0].length - 0.1).abs() < 1e-6);
    // Something without an end gets one only when somebody pulls it.
    let hold = Chosen::item(item(Kind::Hold, 0, 0));
    trim(
        &mut film,
        &hold,
        CLOCK,
        Side::End,
        |end| end - 1.0,
        |_| Some(10.0),
    );
    assert_eq!(film.roles[0].holds[0].length, Some(6.0));
    check(&film);
}

#[test]
fn other_speed_shows_the_same() {
    let mut film = film();
    let walk = item(Kind::Clip, 0, 0);
    retime(&mut film, walk, CLOCK, Side::End, 1.0);
    let first = &film.roles[0].clips[0];
    assert_eq!((first.at, first.length, first.speed), (0.0, 1.0, 2.0));
    let now = retime(&mut film, item(Kind::Clip, 0, 1), CLOCK, Side::Start, 1.0);
    let wave = &film.roles[0].clips[1];
    assert_eq!((wave.at, wave.length, wave.speed), (1.0, 2.0, 0.5));
    assert_eq!(now.items.len(), 1);
}

#[test]
fn two_parts_play_what_the_whole_did() {
    let mut film = film();
    film.role_mut(0).unwrap().clips[0].speed = 2.0;
    let items = [
        item(Kind::Clip, 0, 0),
        item(Kind::Clip, 0, 1),
        item(Kind::Hold, 0, 0),
        item(Kind::Cut, 0, 0),
    ];
    let until = |item: Item| match item.kind {
        Kind::Cut => Some(4.0),
        _ => Some(10.0),
    };
    let now = split(&mut film, &items.into(), CLOCK, 1.5, until);
    // Only the clip and the cut are at that time.
    assert_eq!(
        now.items,
        [item(Kind::Clip, 0, 1), item(Kind::Cut, 0, 1)].into()
    );
    let clips = &film.roles[0].clips;
    assert_eq!(
        (
            clips[0].length,
            clips[1].at,
            clips[1].length,
            clips[1].start
        ),
        (1.5, 1.5, 0.5, 3.0)
    );
    assert_eq!((film.own.cuts.len(), film.own.cuts[1].at), (3, 1.5));
    let now = split(
        &mut film,
        &[item(Kind::Hold, 0, 0)].into(),
        CLOCK,
        5.0,
        until,
    );
    let holds = &film.roles[0].holds;
    assert_eq!(
        (holds[0].length, holds[1].at, holds[1].length),
        (Some(2.0), 5.0, None)
    );
    assert_eq!(now.items, [item(Kind::Hold, 0, 1)].into());
    check(&film);
}

#[test]
fn what_is_copied_comes_to_the_playhead() {
    let mut film = film();
    film.role_mut(0).unwrap().values.push(ValueDef {
        of: "light.intensity".to_owned(),
        parts: vec![Curve::new(vec![Key::new(1.0, 7.0)])],
        ..ValueDef::default()
    });
    let value = CurveId::Value {
        role: 0,
        value: 0,
        part: 0,
    };
    let mut chosen = keys(X, &[1, 2]);
    chosen.keys.insert(value, 0);
    chosen.items.insert(item(Kind::Clip, 0, 1));
    let copied = copy(&film, &chosen);
    assert_eq!((copied.roles.len(), copied.own.cuts.len()), (1, 0));

    // Into the same film: the first of it, at 1 s, comes to 5 s.
    let now = paste(&mut film, &copied, CLOCK, 5.0, None).unwrap();
    assert_eq!(times(&film, X), [0.0, 1.0, 2.0, 5.0, 6.0]);
    assert_eq!(film.roles[0].clips[2].at, 6.0);
    assert_eq!(
        (now.keys.of(X), now.keys.of(value)),
        (&[3, 4][..], &[1][..])
    );
    assert_eq!(now.items, [item(Kind::Clip, 0, 2)].into());
    check(&film);

    // To another role, and into a film that has nobody.
    let now = paste(&mut film, &copied, CLOCK, 0.0, Some(2)).unwrap();
    assert_eq!(film.roles[2].values[0].parts[0].0[0].at, 0.0);
    assert!(now.keys.curves().all(|(id, _)| id.role() == Some(2)));
    let mut other = Film::default();
    paste(&mut other, &copied, CLOCK, 0.0, None).unwrap();
    assert_eq!(other.names(), ["Guard"]);
    check(&other);
    assert!(paste(&mut other, &Film::default(), CLOCK, 0.0, None).is_err());
}

#[test]
fn clips_go_to_another_role() {
    let mut film = film();
    film.role_mut(1).unwrap().clips = vec![clip("idle", 1.0, 1.0)];
    let both = Chosen {
        items: [item(Kind::Clip, 0, 0), item(Kind::Clip, 0, 1)].into(),
        ..Chosen::default()
    };
    let now = hand_over(&mut film, &both, 1);
    let names: Vec<&str> = film.roles[1]
        .clips
        .iter()
        .map(|clip| clip.clip.as_str())
        .collect();
    assert_eq!(names, ["walk", "idle", "wave"]);
    assert!(film.roles[0].clips.is_empty());
    assert_eq!(
        now.items,
        [item(Kind::Clip, 1, 0), item(Kind::Clip, 1, 2)].into()
    );
}

#[test]
fn thin_curves_look_the_same() {
    let mut film = film();
    film.role_mut(0).unwrap().moves.position[0] = Curve::new(
        (0..=100)
            .map(|frame| {
                let at = frame as f32 / 10.0;
                Key::new(at, (at * 0.6).sin() * 3.0)
            })
            .collect(),
    );
    let before = film.curve(X).unwrap().clone();
    let all = keys(X, &(0..=100).collect::<Vec<_>>());
    let now = thin_out(&mut film, &all.keys, CLOCK, 0.02);
    let after = film.curve(X).unwrap().clone();
    assert!(after.0.len() < 40, "{} keys are left", after.0.len());
    assert_eq!(now.of(X).len(), after.0.len());
    for frame in 0..=200 {
        let time = f64::from(frame) / 20.0;
        let off = (before.at(time).unwrap() - after.at(time).unwrap()).abs();
        assert!(off <= 0.021, "{off} at {time}");
    }
    // And with a key on every frame they are as they were again.
    let now = bake(&mut film, &now, CLOCK);
    assert_eq!((now.of(X).len(), times(&film, X).len()), (101, 101));
    for frame in 0..=100 {
        let time = f64::from(frame) / 10.0;
        let off = (after.at(time).unwrap() - film.curve(X).unwrap().at(time).unwrap()).abs();
        assert!(off < 1e-4, "{off} at {time}");
    }
}

#[test]
fn ways_and_handles() {
    let mut film = film();
    let all = keys(X, &[0, 1, 2]);
    let before = film.curve(X).unwrap().clone();
    set_way(&mut film, &all.keys, Way::Hand);
    let after = film.curve(X).unwrap().clone();
    assert!((0..=20).all(|i| before.at(f64::from(i) * 0.1) == after.at(f64::from(i) * 0.1)));
    level(&mut film, &all.keys);
    let slope = |film: &Film, at: usize| film.curve(X).unwrap().handles(at).map(|h| h.slope);
    assert_eq!(slope(&film, 1), [0.0, 0.0]);
    let middle = &mut film.curve_mut(X).unwrap().0[1];
    let (arrive, leave) = (Handle::new(1.0), Handle::new(3.0));
    middle.ease = Ease::Free { arrive, leave };
    straighten(&mut film, &all.keys);
    assert_eq!(slope(&film, 1), [2.0, 2.0]);
    // From a line somebody pulls handles that are in the line.
    set_way(&mut film, &all.keys, Way::Linear);
    let Ease::Free { arrive, leave } = by_hand(film.curve(X).unwrap(), 1) else {
        panic!("it is by hand");
    };
    assert_eq!((arrive.slope, leave.slope), (2.0, 2.0));
    assert_eq!(
        (nearest_turn(350.0, 10.0), nearest_turn(-10.0, 355.0)),
        (370.0, -5.0)
    );
}

#[test]
fn names_change_everywhere() {
    let mut film = film();
    assert!(rename(&mut film, 2, "Guard").is_err() && rename(&mut film, 2, " ").is_err());
    rename(&mut film, 2, "Gate").unwrap();
    rename(&mut film, 1, "Eye").unwrap();
    assert_eq!(film.roles[0].holds[0].to, "Gate");
    assert_eq!(film.own.cuts[0].camera.as_deref(), Some("Eye"));
    check(&film);
    assert_eq!(
        (free_name(&film, "Eye"), free_name(&film, "New")),
        ("Eye 2".into(), "New".into())
    );

    let new = duplicate_roles(&mut film, &[0, 1].into());
    assert_eq!(film.names(), ["Guard", "Guard 2", "Eye", "Eye 2", "Gate"]);
    assert_eq!(new, [1, 3].into());
    remove_roles(&mut film, &[2, 4].into());
    // What it held on to and who showed the picture are gone.
    assert_eq!(film.names(), ["Guard", "Guard 2", "Eye 2"]);
    assert!(film.roles[0].holds.is_empty());
    assert_eq!(film.own.cuts.len(), 1);
    check(&film);
}

#[test]
fn roles_change_places() {
    let mut film = film();
    let order = move_roles(&mut film, &[2].into(), Some(0), "Set");
    assert_eq!(
        (film.names(), order),
        (names(["Door", "Guard", "Camera"]), [0].into())
    );
    assert_eq!(film.roles[0].folder, "Set");
    let order = move_roles(&mut film, &[0, 1].into(), None, "");
    assert_eq!(
        (film.names(), order),
        (names(["Camera", "Door", "Guard"]), [1, 2].into())
    );
    assert!(film.roles.iter().all(|role| role.folder.is_empty()));
}

fn names(names: [&str; 3]) -> Vec<String> {
    names.map(str::to_owned).to_vec()
}

#[test]
fn everything_on_one_side_of_a_time() {
    let mut film = film();
    let after = beside(&film, 2.0, true);
    assert_eq!(after.keys.of(X), [2]);
    assert_eq!(after.items.len(), 3);
    film.role_mut(0).unwrap().locked = vec![sequence::RoleTrack::All];
    // What is locked stays where it is.
    let all = beside(&film, 0.0, true);
    assert_eq!((all.keys.len(), all.items.len()), (0, 2));
}

#[test]
fn a_step_only_copies_what_it_changes() {
    let before = film();
    let mut now = before.clone();
    set_key(&mut now, X, 1.5, 9.0);
    assert!(!Arc::ptr_eq(&before.roles[0], &now.roles[0]));
    assert!(Arc::ptr_eq(&before.roles[1], &now.roles[1]));
    assert_eq!(Chosen::of_changed(&before, &now), keys(X, &[2]));
    now.own.marks.push(MarkDef::default());
    let found = Chosen::of_changed(&before, &now);
    assert_eq!(found.items, [item(Kind::Mark, 0, 0)].into());
}

#[test]
fn unrest_is_softened_and_turns_go_the_short_way() {
    let mut film = film();
    let turn = CurveId::Move { role: 0, which: 4 };
    let curve = |values: &[f32]| {
        let keys = values
            .iter()
            .enumerate()
            .map(|(at, value)| Key::new(at as f32, *value));
        Curve::new(keys.collect())
    };
    *film.curve_mut(X).unwrap() = curve(&[0.0, 4.0, 0.0, 4.0]);
    soften(&mut film, &keys(X, &[0, 1, 2, 3]).keys);
    assert_eq!(values(&film, X), [0.0, 2.0, 2.0, 4.0]);
    *film.curve_mut(turn).unwrap() = curve(&[170.0, -170.0, -150.0, 900.0]);
    unwind(&mut film, &keys(turn, &[0, 1, 2, 3]).keys);
    assert_eq!(values(&film, turn), [170.0, 190.0, 210.0, 180.0]);
    // A place is not a turn.
    *film.curve_mut(X).unwrap() = curve(&[170.0, -170.0]);
    unwind(&mut film, &keys(X, &[0, 1]).keys);
    assert_eq!(values(&film, X), [170.0, -170.0]);
}

#[test]
fn what_is_on_or_off_holds() {
    let mut film = film();
    let role = film.role_mut(0).unwrap();
    role.values = ["visible", "glow"]
        .map(|of| ValueDef {
            of: of.to_owned(),
            parts: vec![Curve::default(); if of == "glow" { 3 } else { 1 }],
            ..ValueDef::default()
        })
        .to_vec();
    let of = |value| CurveId::Value {
        role: 0,
        value,
        part: 0,
    };
    let eases = |film: &Film, id| -> Vec<Ease> {
        let keys = film.curve(id).unwrap().0.iter();
        keys.map(|key| key.ease).collect()
    };
    for (value, usual) in [(0, Ease::Hold), (1, Ease::Smooth)] {
        assert_eq!(set_key(&mut film, of(value), 2.0, 0.0), Some(0));
        assert_eq!(set_key(&mut film, of(value), 1.0, 1.0), Some(0));
        assert_eq!(eases(&film, of(value)), [usual; 2]);
        // One that somebody made another way stays that way.
        film.curve_mut(of(value)).unwrap().0[1].ease = Ease::Linear;
        assert_eq!(set_key(&mut film, of(value), 2.0, 1.0), Some(1));
        assert_eq!(eases(&film, of(value)), [usual, Ease::Linear]);
    }
}
