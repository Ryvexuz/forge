use sequence::{ClipDef, CutDef, Key, RoleDef, SoundDef};

use super::*;
use crate::film::CurveId;
use crate::time::Shown;

const CLOCK: Clock = Clock {
    rate: 10.0,
    shown: Shown::Timecode,
};
const X: CurveId = CurveId::Move { role: 0, which: 0 };

/// Clips from 0 to 2, 3 to 5 and 6 to 7, with keys at 0, 1 and 2, and cuts at 0, 2 and 4.
fn film() -> Film {
    let clip = |name: &str, at, length| ClipDef {
        at,
        length,
        start: 0.5,
        blend_in: 0.2,
        clip: name.to_owned(),
        ..ClipDef::default()
    };
    let mut guard = RoleDef {
        name: "Guard".to_owned(),
        clips: vec![
            clip("a", 0.0, 2.0),
            clip("b", 3.0, 2.0),
            clip("c", 6.0, 1.0),
        ],
        ..RoleDef::default()
    };
    let keys = [0.0, 1.0, 2.0].map(|at| Key::new(at, at));
    guard.moves.position[0] = sequence::Curve::new(keys.to_vec());
    let mut film = Film::default();
    film.roles.push(std::sync::Arc::new(guard));
    film.own.cuts = [0.0, 2.0, 4.0]
        .map(|at| CutDef {
            at,
            ..CutDef::default()
        })
        .to_vec();
    film
}

fn clips(places: &[usize]) -> Chosen {
    let item = |&at: &usize| Item {
        kind: Kind::Clip,
        role: 0,
        at,
    };
    Chosen {
        items: places.iter().map(item).collect(),
        ..Chosen::default()
    }
}

/// The name, beginning and end of each clip.
fn now(film: &Film) -> Vec<(&str, f32, f32)> {
    let clips = film.roles[0].clips.iter();
    clips
        .map(|clip| (&*clip.clip, clip.at, clip.end()))
        .collect()
}

fn none(_: Item) -> Option<f64> {
    None
}

fn nothing(_: &Film, _: Item) -> Option<f64> {
    None
}

#[test]
fn what_follows_is_pushed_and_pulled_along() {
    let mut film = film();
    assert_eq!(push(&mut film, &clips(&[1]), CLOCK, 1.5), clips(&[1]));
    assert_eq!(
        now(&film),
        [("a", 0.0, 2.0), ("b", 4.5, 6.5), ("c", 7.5, 8.5)]
    );
    // Never past what stays.
    push(&mut film, &clips(&[1]), CLOCK, -9.0);
    assert_eq!(
        now(&film),
        [("a", 0.0, 2.0), ("b", 0.0, 2.0), ("c", 3.0, 4.0)]
    );

    let mut chosen = Chosen::default();
    chosen.keys.set(X, vec![1]);
    push(&mut film, &chosen, CLOCK, -5.0);
    let times = |film: &Film| {
        film.curve(X)
            .unwrap()
            .0
            .iter()
            .map(|k| k.at)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        times(&film),
        [0.0, 0.1, 1.1],
        "keys keep a frame between them"
    );
    assert_eq!(film.def().check(), Ok(()));
}

#[test]
fn trimming_keeps_the_gaps() {
    let mut film = film();
    trim(
        &mut film,
        &clips(&[0]),
        CLOCK,
        Side::End,
        |at| at + 1.0,
        none,
    );
    assert_eq!(
        now(&film),
        [("a", 0.0, 3.0), ("b", 4.0, 6.0), ("c", 7.0, 8.0)]
    );
    // At the start it stays where it is, and shows what comes later.
    trim(
        &mut film,
        &clips(&[1]),
        CLOCK,
        Side::Start,
        |at| at + 0.5,
        none,
    );
    assert_eq!(
        now(&film),
        [("a", 0.0, 3.0), ("b", 4.0, 5.5), ("c", 6.5, 7.5)]
    );
    assert_eq!(film.roles[0].clips[1].start, 1.0);
    // Not earlier than what it plays begins.
    trim(
        &mut film,
        &clips(&[1]),
        CLOCK,
        Side::Start,
        |at| at - 9.0,
        none,
    );
    assert_eq!(film.roles[0].clips[1].start, 0.0);
    assert_eq!(now(&film)[1], ("b", 4.0, 6.5));
    // Both at once, and the last one goes along twice.
    trim(
        &mut film,
        &clips(&[0, 1]),
        CLOCK,
        Side::End,
        |at| at - 0.5,
        none,
    );
    assert_eq!(
        now(&film),
        [("a", 0.0, 2.5), ("b", 3.5, 5.5), ("c", 6.5, 7.5)]
    );
    let cut = Chosen {
        items: [Item {
            kind: Kind::Cut,
            role: 0,
            at: 1,
        }]
        .into(),
        ..Chosen::default()
    };
    trim(&mut film, &cut, CLOCK, Side::Start, |at| at + 1.0, none);
    let cuts: Vec<f32> = film.own.cuts.iter().map(|cut| cut.at).collect();
    assert_eq!(cuts, [0.0, 3.0, 5.0]);
}

#[test]
fn taking_out_closes_the_gap() {
    let mut film = film();
    close(&mut film, &clips(&[1]), CLOCK, none);
    assert_eq!(now(&film), [("a", 0.0, 2.0), ("c", 4.0, 5.0)]);
    // Time that others fill as well stays.
    film.role_mut(0).unwrap().clips[0].length = 4.5;
    close(&mut film, &clips(&[1]), CLOCK, none);
    assert_eq!(now(&film), [("a", 0.0, 4.5)]);
    close(&mut film, &clips(&[0]), CLOCK, none);
    assert!(now(&film).is_empty());
}

#[test]
fn what_is_covered_makes_way() {
    // The last one covers the end of the first and the beginning of the second.
    let mut film = film();
    let last = &mut film.role_mut(0).unwrap().clips[2];
    (last.at, last.length) = (1.0, 3.0);
    let clips_now = &mut film.role_mut(0).unwrap().clips;
    clips_now.swap(1, 2);
    let chosen = replace(&mut film, &clips(&[1]), nothing);
    assert_eq!(
        now(&film),
        [("a", 0.0, 1.0), ("c", 1.0, 4.0), ("b", 4.0, 5.0)]
    );
    assert_eq!(chosen, clips(&[1]));
    let b = &film.roles[0].clips[2];
    assert_eq!(
        (b.start, b.blend_in),
        (1.5, 0.0),
        "it goes on where it was, without a blend"
    );

    // Inside of another one there are two parts of that.
    film.role_mut(0).unwrap().clips[2].at = 2.0;
    film.role_mut(0).unwrap().clips[2].length = 0.5;
    let chosen = replace(&mut film, &clips(&[2]), nothing);
    assert_eq!(
        now(&film),
        [
            ("a", 0.0, 1.0),
            ("c", 1.0, 2.0),
            ("b", 2.0, 2.5),
            ("c", 2.5, 4.0)
        ]
    );
    assert_eq!(chosen, clips(&[2]));
    // One that is covered as a whole is gone.
    film.role_mut(0).unwrap().clips[0].length = 9.0;
    assert_eq!(replace(&mut film, &clips(&[0]), nothing), clips(&[0]));
    assert_eq!(now(&film), [("a", 0.0, 9.0)]);
    assert_eq!(film.def().check(), Ok(()));
}

#[test]
fn what_is_put_among_others_gets_room() {
    let mut film = film();
    let new = ClipDef {
        at: 3.0,
        length: 1.5,
        clip: "new".to_owned(),
        ..ClipDef::default()
    };
    film.role_mut(0).unwrap().clips.insert(2, new);
    let chosen = Others::Push.settle(&mut film, &clips(&[2]), CLOCK, nothing);
    assert_eq!(
        now(&film),
        [
            ("a", 0.0, 2.0),
            ("new", 3.0, 4.5),
            ("b", 4.5, 6.5),
            ("c", 7.5, 8.5)
        ]
    );
    assert_eq!(chosen, clips(&[1]));
    assert_eq!(
        Others::Stay.settle(&mut film, &chosen, CLOCK, nothing),
        chosen
    );
}

#[test]
fn sounds_end_when_somebody_knows() {
    let mut film = film();
    let sound = |at| SoundDef {
        at,
        sound: "bell".to_owned(),
        ..SoundDef::default()
    };
    film.own.sounds = vec![sound(0.0), sound(3.0)];
    let first = Chosen {
        items: [Item {
            kind: Kind::Sound,
            role: 0,
            at: 0,
        }]
        .into(),
        ..Chosen::default()
    };
    let lasts = |film: &Film, item: Item| Some(f64::from(film.at(item)?) + 2.0);
    let as_it_was = film.clone();
    close(&mut film, &first, CLOCK, |item| lasts(&as_it_was, item));
    assert_eq!(
        film.own.sounds.iter().map(|s| s.at).collect::<Vec<_>>(),
        [1.0]
    );
}
