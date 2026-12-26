//! The cutscene editor, used through mouse, keyboard and screen reader only.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use game_audio::{AudioEngine, EngineConfig};
use sequence::{
    Blend, ClipDef, Curve, CutDef, Ease, Fill, HoldDef, Key as CurveKey, LineDef, MarkDef, NoteDef,
    RoleDef, SequenceDef, ShotDef, SoundDef, Track, ValueDef,
};
use sequence_screen::{Around, Files, Place, Rehearsal, SequenceScreen, Thing};
use studio_ui::accesskit::{Action, Role, Toggled};
use studio_ui::egui::Event;
use studio_ui::harness::{Harness, Node};
use studio_ui::{Key, Modifiers, PointerButton, Pos2, Theme, pos2, vec2};
use words::{Book, Table};

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const PATH: &str = "scenes/gate.bsseq";

fn curve(keys: &[(f32, f32)]) -> Curve {
    let keys = keys.iter().map(|&(at, value)| CurveKey::new(at, value));
    Curve::new(keys.collect())
}

fn role(name: &str) -> RoleDef {
    RoleDef {
        name: name.to_owned(),
        ..RoleDef::default()
    }
}

/// Something on every kind of track.
fn scene() -> SequenceDef {
    let clip = |clip: &str, at, length| ClipDef {
        at,
        length,
        clip: clip.to_owned(),
        ..ClipDef::default()
    };
    let mut guard = role("Guard");
    guard.moves.position = [
        curve(&[(0.0, 0.0), (2.0, 4.0), (4.0, 8.0)]),
        curve(&[(0.0, 0.0)]),
        curve(&[(0.0, 1.0), (4.0, 3.0)]),
    ];
    guard.clips = vec![clip("walk", 0.0, 3.0), clip("wave", 4.0, 2.0)];
    guard.holds = vec![HoldDef {
        at: 7.0,
        length: Some(1.0),
        to: "Lamp".to_owned(),
        joint: None,
    }];
    let mut lamp = role("Lamp");
    lamp.values = vec![ValueDef {
        of: "light.intensity".to_owned(),
        parts: vec![curve(&[(1.0, 5.0), (3.0, 1.0)])],
        ..ValueDef::default()
    }];
    SequenceDef {
        length: 10.0,
        roles: vec![guard, lamp, role("Camera")],
        cuts: vec![CutDef {
            at: 0.0,
            camera: Some("Camera".to_owned()),
            blend: 0.0,
        }],
        sounds: vec![SoundDef {
            at: 1.0,
            sound: "../sounds/bell.wav".to_owned(),
            ..SoundDef::default()
        }],
        marks: vec![MarkDef {
            at: 5.0,
            name: "open".to_owned(),
            ..MarkDef::default()
        }],
        lines: vec![LineDef {
            at: 2.0,
            length: 2.0,
            who: Some("Guard".to_owned()),
            text: "Halt".to_owned(),
        }],
        shots: vec![ShotDef {
            at: 8.0,
            length: 2.0,
            sequence: "end.bsseq".to_owned(),
            ..ShotDef::default()
        }],
        fade: curve(&[(0.0, 1.0), (1.0, 0.0)]),
        notes: vec![NoteDef {
            at: 6.0,
            text: "Longer".to_owned(),
            color: None,
        }],
        ..SequenceDef::default()
    }
}

/// A tone of a second.
fn wave() -> Vec<u8> {
    let rate = 8000u32;
    let mut out = Vec::new();
    out.extend(b"RIFF");
    out.extend((36 + rate * 2).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend([1u16, 1].map(u16::to_le_bytes).concat());
    out.extend([rate, rate * 2].map(u32::to_le_bytes).concat());
    out.extend([2u16, 16].map(u16::to_le_bytes).concat());
    out.extend(b"data");
    out.extend((rate * 2).to_le_bytes());
    let sample = |at: u32| {
        let turn = f64::from(at) * 440.0 / f64::from(rate) * std::f64::consts::TAU;
        (turn.sin() * 12000.0) as i16
    };
    out.extend((0..rate).flat_map(|at| sample(at).to_le_bytes()));
    out
}

fn folder(name: &str, def: &SequenceDef) -> Folder {
    let id = std::process::id();
    let to = std::env::temp_dir().join(format!("forge-sequence-screen-{name}-{id}"));
    let _ = fs::remove_dir_all(&to);
    fs::create_dir_all(to.join("scenes")).unwrap();
    fs::create_dir_all(to.join("sounds")).unwrap();
    fs::write(to.join("sounds/bell.wav"), wave()).unwrap();
    let bank = r#"{ "version": 1, "events": { "ring": { "sound": "bell.wav" } } }"#;
    fs::write(to.join("sounds/main.bsbank"), bank).unwrap();
    let end = SequenceDef {
        length: 4.0,
        ..SequenceDef::default()
    };
    fs::write(to.join("scenes/end.bsseq"), end.to_json().unwrap()).unwrap();
    fs::write(to.join(PATH), def.to_json().unwrap()).unwrap();
    Folder(to.canonicalize().unwrap())
}

/// The editor and what stands in for the level.
struct State {
    screen: SequenceScreen,
    level: Rehearsal,
}

type Screen = Harness<State>;

fn stage() -> Rehearsal {
    let thing = |clips: &[(&str, f32)], values: &[(&str, &[f32])]| Thing {
        clips: clips
            .iter()
            .map(|(name, long)| ((*name).to_owned(), *long))
            .collect(),
        values: (values.iter())
            .map(|(name, now)| ((*name).to_owned(), now.to_vec()))
            .collect(),
        joints: vec!["hand.r".to_owned()],
        ..Thing::default()
    };
    let mut level = Rehearsal::default();
    level.things = BTreeMap::from([
        (
            "Guard".to_owned(),
            thing(&[("walk", 1.5), ("wave", 2.0)], &[]),
        ),
        (
            "Lamp".to_owned(),
            thing(
                &[],
                &[
                    ("light.color", &[1.0; 3]),
                    ("light.intensity", &[2.0]),
                    ("visible", &[1.0]),
                ],
            ),
        ),
        ("Camera".to_owned(), thing(&[], &[("camera.fov", &[60.0])])),
        ("Door".to_owned(), thing(&[], &[])),
    ]);
    level.eye = Some(Place {
        position: [1.0, 2.0, 3.0],
        ..Place::default()
    });
    level
}

fn open_with(folder: &Folder, size: [f32; 2], scale: f32) -> Screen {
    let mut screen = SequenceScreen::open(&folder.0, PATH).unwrap();
    screen.play_through(Box::new(|| {
        let mut config = EngineConfig::default();
        config.mixer.reverb.wet_level = 0.0;
        AudioEngine::try_new_offline(config).map_err(|e| e.to_string())
    }));
    let state = State {
        screen,
        level: stage(),
    };
    let known = |paths: &[&str]| paths.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>();
    let sequences = known(&[PATH, "scenes/end.bsseq"]);
    let sounds = known(&["sounds/bell.wav"]);
    let prefabs = known(&["soldier"]);
    let texts = r#"{ "format": "game-words", "version": 1, "language": "en", "source": true,
        "texts": { "guard": "Guard", "guard.halt": "Halt! Who goes there?" } }"#;
    let words = Arc::new(Book::new([Table::from_json(texts).unwrap()]).unwrap());
    Harness::with(size, scale, Theme::Dark, state, move |ui, state| {
        let mut around = Around {
            stage: &mut state.level,
            files: Files {
                sequences: &sequences,
                sounds: &sounds,
                prefabs: &prefabs,
                words: Some(&words),
                ..Files::default()
            },
            active: true,
        };
        state.screen.show(ui, &mut around);
    })
}

fn open(folder: &Folder) -> Screen {
    let mut h = open_with(folder, [1280.0, 900.0], 1.0);
    // How long the sound is.
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while bar(&h, "Sound bell")
        .value
        .is_none_or(|value| !value.contains("to"))
    {
        assert!(std::time::Instant::now() < end, "{}", h.tree_text());
        std::thread::sleep(std::time::Duration::from_millis(5));
        h.frame();
    }
    h
}

fn film(h: &Screen) -> SequenceDef {
    h.state.screen.def()
}

/// An item or a key on the timeline.
fn bar(h: &Screen, name: &str) -> Node {
    h.find(Role::ListBoxOption, name)
}

fn track(h: &Screen, name: &str) -> Node {
    h.find(Role::TreeItem, name)
}

/// Where a time is on a track.
fn at(h: &Screen, name: &str, seconds: f64) -> Pos2 {
    let unit = scale(h);
    let zero = bar(h, "Cut Camera").rect.left();
    pos2(
        zero + (seconds * unit) as f32,
        track(h, name).rect.center().y,
    )
}

/// Points in a second: the cut goes on to the end.
fn scale(h: &Screen) -> f64 {
    f64::from(bar(h, "Cut Camera").rect.width()) / f64::from(film(h).length)
}

fn undo(h: &mut Screen) {
    h.key_with(Modifiers::CTRL, Key::Z);
    h.settle();
}

fn redo(h: &mut Screen) {
    h.key_with(Modifiers::CTRL | Modifiers::SHIFT, Key::Z);
    h.settle();
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-4
}

/// Puts the playhead somewhere by typing it.
fn go(h: &mut Screen, time: &str) {
    let field = h.find(Role::TextInput, "Time").rect.center();
    h.double_click_at(field);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text(time);
    h.key(Key::Enter);
    h.settle();
}

/// Types into a field with a number.
fn fill(h: &mut Screen, name: &str, value: &str) {
    let field = h.find(Role::SpinButton, name).rect.center();
    h.double_click_at(field);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text(value);
    h.key(Key::Enter);
    h.settle();
}

/// Gives the keyboard to the timeline, at a place with nothing.
fn focus(h: &mut Screen) {
    let empty = at(h, "Black Bars", 9.0);
    h.click_at(empty);
    h.settle();
}

/// Writes the window to the folder in `SEQUENCE_SCREEN_PICTURES`, for people to look at.
fn picture(h: &Screen, name: &str) {
    if let Some(folder) = std::env::var_os("SEQUENCE_SCREEN_PICTURES") {
        let path = PathBuf::from(folder).join(format!("{name}.png"));
        fs::write(path, h.image().encode_png().unwrap()).unwrap();
    }
}

#[test]
fn everything_has_a_name_at_every_size() {
    let folder = folder("names", &scene());
    for (size, scale) in [
        ([1280.0, 800.0], 1.0),
        ([1280.0, 800.0], 1.5),
        ([1280.0, 800.0], 2.0),
        ([520.0, 300.0], 1.0),
    ] {
        let mut h = open_with(&folder, size, scale);
        assert_eq!(h.state.screen.problem(), None);
        for name in [
            "Guard Clip walk",
            "Guard Clip wave",
            "Cut Camera",
            "Mark open",
        ] {
            if size[1] > 500.0 {
                h.click(Role::ListBoxOption, name);
                h.settle();
                assert!(bar(&h, name).selected == Some(true), "{name}");
            }
            let unnamed = h.unnamed_controls();
            assert!(unnamed.is_empty(), "{name}, {size:?}, {scale}: {unnamed:?}");
        }
        picture(&h, &format!("items-{}-{scale}", size[0]));
        // Its button is not higher or lower than those beside it.
        let height = |name: &str| h.find(Role::Button, name).rect.center().y;
        assert!((height("Add") - height("Play")).abs() < 0.6, "{size:?}");
        h.click(Role::TreeItem, "Guard Position");
        h.key(Key::C);
        h.settle();
        assert!(h.try_find(Role::Canvas, "Curves").is_some(), "{size:?}");
        picture(&h, &format!("curves-{}-{scale}", size[0]));
        assert!(h.unnamed_controls().is_empty());
        assert!(!h.state.screen.is_dirty(), "looking changes nothing");
    }
}

#[test]
fn the_playhead_goes_where_it_is_put_and_steps_by_frames() {
    let folder = folder("playhead", &scene());
    let mut h = open(&folder);
    let ruler = h.find(Role::Slider, "Playhead").rect;
    let from = pos2(at(&h, "Guard", 1.0).x, ruler.bottom() - 4.0);
    let to = pos2(at(&h, "Guard", 3.0).x, from.y);
    h.click_at(from);
    assert!(
        close(h.state.screen.time(), 1.0),
        "{}",
        h.state.screen.time()
    );
    h.drag(from, to);
    assert!(
        close(h.state.screen.time(), 3.0),
        "{}",
        h.state.screen.time()
    );
    assert_eq!(h.state.level.time, Some(h.state.screen.time()));
    focus(&mut h);
    let frame = 1.0 / 30.0;
    h.key(Key::ArrowRight);
    assert!(close(h.state.screen.time(), 3.0 + frame));
    h.key_with(Modifiers::SHIFT, Key::ArrowLeft);
    assert!(close(h.state.screen.time(), 3.0 - 9.0 * frame));
    // To the key before, of the tracks that show, and to both ends.
    h.key(Key::Home);
    assert!(close(h.state.screen.time(), 0.0));
    h.key(Key::Period);
    assert!(
        close(h.state.screen.time(), 1.0),
        "{}",
        h.state.screen.time()
    );
    h.key(Key::End);
    assert!(close(h.state.screen.time(), 10.0));
    go(&mut h, "4:15");
    assert!(close(h.state.screen.time(), 4.5));
    go(&mut h, "2.5s");
    assert!(close(h.state.screen.time(), 2.5));
    go(&mut h, "soon");
    assert_eq!(h.state.screen.problem(), Some("`soon` is not a time"));
    assert!(close(h.state.screen.time(), 2.5));
    assert!(!h.state.screen.is_dirty());
}

#[test]
fn it_plays_stops_and_goes_round() {
    let folder = folder("plays", &scene());
    let mut h = open(&folder);
    go(&mut h, "1s");
    h.click(Role::Button, "Play");
    let before = h.state.screen.time();
    for _ in 0..60 {
        h.frame();
    }
    let gone = h.state.screen.time() - before;
    assert!((gone - 1.0).abs() < 0.05, "{gone}");
    assert_eq!(h.state.level.speed, 1.0);
    h.click(Role::Button, "Pause");
    assert!(!h.state.screen.is_playing());
    // It stands on a frame.
    let frame = h.state.screen.time() * 30.0;
    assert!((frame - frame.round()).abs() < 1e-3, "{frame}");
    let heard = &h.state.level.happened;
    assert_eq!(
        heard
            .iter()
            .filter(|what| what.ends_with("bell.wav"))
            .count(),
        1
    );

    // A loop from 5 to 6: what is on the way happens in every round.
    focus(&mut h);
    go(&mut h, "4.5s");
    focus(&mut h);
    h.key(Key::I);
    go(&mut h, "5.5s");
    focus(&mut h);
    h.key(Key::O);
    let range = h.state.screen.range().unwrap();
    assert!(close(range.0, 4.5) && close(range.1, 5.5), "{range:?}");
    h.state.level.happened.clear();
    h.key(Key::Space);
    assert!(h.state.screen.is_playing());
    for _ in 0..150 {
        h.frame();
        let time = h.state.screen.time();
        assert!((4.5..=5.5).contains(&time), "{time}");
    }
    let open = h.state.level.happened.iter().filter(|what| *what == "open");
    assert!(
        (2..=3).contains(&open.count()),
        "{:?}",
        h.state.level.happened
    );
    h.key(Key::Space);
    assert!(!h.state.screen.is_playing());
    // Backwards, and everything as it was before.
    h.key_with(Modifiers::SHIFT, Key::Slash);
    assert_eq!(h.state.screen.range(), None);
    h.key(Key::J);
    let before = h.state.screen.time();
    for _ in 0..30 {
        h.frame();
    }
    assert!((before - h.state.screen.time() - 0.5).abs() < 0.05);
    h.click(Role::Button, "Stop and Put Everything Back");
    assert_eq!((h.state.level.time, h.state.screen.time()), (None, 0.0));
}

#[test]
fn items_are_chosen_one_by_one_and_in_a_box() {
    let folder = folder("choose", &scene());
    let mut h = open(&folder);
    let on = |h: &Screen| -> Vec<String> {
        let all = h.nodes().iter();
        all.filter(|node| node.role == Role::ListBoxOption && node.selected == Some(true))
            .map(|node| node.name.clone())
            .collect()
    };
    h.click(Role::ListBoxOption, "Guard Clip walk");
    h.settle();
    assert_eq!(on(&h), ["Guard Clip walk"]);
    h.hold(Modifiers::CTRL);
    h.click(Role::ListBoxOption, "Guard Clip wave");
    h.settle();
    assert_eq!(on(&h), ["Guard Clip walk", "Guard Clip wave"]);
    h.click(Role::ListBoxOption, "Guard Clip walk");
    h.hold(Modifiers::NONE);
    h.settle();
    assert_eq!(on(&h), ["Guard Clip wave"]);
    // A box around the first seconds of the clips and what the guard holds.
    let from = at(&h, "Guard Clips", 3.5) + vec2(0.0, -9.0);
    let to = at(&h, "Guard Holds On To", 7.5) + vec2(0.0, 4.0);
    h.drag(from, to);
    h.settle();
    assert_eq!(on(&h), ["Guard Clip wave", "Guard Hold Lamp"]);
    let empty = at(&h, "Black Bars", 9.0);
    h.click_at(empty);
    h.settle();
    assert_eq!(on(&h), Vec::<String>::new());
    // Screen readers choose them too.
    let node = bar(&h, "Mark open");
    h.accessibility_action(&node, Action::Click, None);
    assert_eq!(on(&h), ["Mark open"]);
    focus(&mut h);
    h.key_with(Modifiers::CTRL, Key::A);
    h.settle();
    assert!(on(&h).len() > 12, "{:?}", on(&h));
    assert!(!h.state.screen.is_dirty());
}

#[test]
fn items_move_and_snap_in_one_step_for_each_drag() {
    let folder = folder("move", &scene());
    let mut h = open(&folder);
    let old = film(&h);
    let from = bar(&h, "Guard Clip wave").rect.center();
    let unit = scale(&h) as f32;
    // To the end of the other clip, which it meets although the hand is not exact.
    h.drag(from, from + vec2(-unit - 3.0, 0.0));
    let clips = film(&h).roles[0].clips.clone();
    assert_eq!(clips.iter().map(|c| c.at).collect::<Vec<_>>(), [0.0, 3.0]);
    // Over it, on a frame, and there they go over into each other.
    let from = bar(&h, "Guard Clip wave").rect.center();
    h.drag(from, from + vec2(-unit * 0.71, 0.0));
    let at = film(&h).roles[0].clips[1].at;
    let frame = at * 30.0;
    assert!(
        (frame - frame.round()).abs() < 1e-3 && (2.2..2.4).contains(&at),
        "{at}"
    );
    undo(&mut h);
    assert_eq!(film(&h).roles[0].clips, clips);
    undo(&mut h);
    assert_eq!(film(&h), old);
    assert!(!h.state.screen.is_dirty(), "it is as in the file again");
    redo(&mut h);
    assert_eq!(film(&h).roles[0].clips, clips);
    // Escape gives up a drag.
    let from = bar(&h, "Mark open").rect.left_center() + vec2(4.0, 0.0);
    h.drag_hold(from, from + vec2(60.0, 0.0));
    assert_ne!(film(&h).marks[0].at, 5.0);
    h.key(Key::Escape);
    h.release();
    h.settle();
    assert_eq!(film(&h).marks[0].at, 5.0);
    assert_eq!(h.state.screen.undo_label(), Some("Move"));
}

#[test]
fn items_are_trimmed_split_and_deleted() {
    let folder = folder("trim", &scene());
    let mut h = open(&folder);
    let unit = scale(&h) as f32;
    let walk = |h: &Screen| {
        let clip = film(h).roles[0].clips[0].clone();
        (clip.at, clip.length, clip.start)
    };
    let edge = bar(&h, "Guard Clip walk").rect;
    h.drag(
        pos2(edge.right() - 2.0, edge.center().y),
        pos2(edge.right() - 2.0 - unit, edge.center().y),
    );
    assert_eq!(walk(&h), (0.0, 2.0, 0.0));
    let edge = bar(&h, "Guard Clip walk").rect;
    h.drag(
        pos2(edge.left() + 2.0, edge.center().y),
        pos2(edge.left() + 2.0 + unit, edge.center().y),
    );
    // What is seen of it stays where it was, so it begins later in the clip.
    assert_eq!(walk(&h), (1.0, 1.0, 1.0));
    undo(&mut h);
    undo(&mut h);
    assert_eq!(walk(&h), (0.0, 3.0, 0.0));

    h.click(Role::ListBoxOption, "Guard Clip walk");
    go(&mut h, "1s");
    h.click(Role::ListBoxOption, "Guard Clip walk");
    h.key_with(Modifiers::CTRL, Key::Slash);
    h.settle();
    let clips = film(&h).roles[0].clips.clone();
    let places: Vec<_> = clips.iter().map(|c| (c.at, c.length, c.start)).collect();
    assert_eq!(places, [(0.0, 1.0, 0.0), (1.0, 2.0, 1.0), (4.0, 2.0, 0.0)]);
    undo(&mut h);
    assert_eq!(film(&h).roles[0].clips.len(), 2);

    h.click(Role::ListBoxOption, "Guard Clip walk");
    h.key(Key::Delete);
    h.settle();
    assert_eq!(film(&h).roles[0].clips.len(), 1);
    assert_eq!(h.state.screen.undo_label(), Some("Delete"));
    undo(&mut h);
    assert_eq!(film(&h).roles[0].clips.len(), 2);
}

#[test]
fn what_is_copied_can_be_put_elsewhere_and_to_another_role() {
    let folder = folder("copy", &scene());
    let mut h = open(&folder);
    h.click(Role::ListBoxOption, "Guard Clip wave");
    h.key_with(Modifiers::CTRL, Key::C);
    h.settle();
    let copied = h.requests.iter().rev().find_map(|request| match request {
        studio_ui::egui::OutputCommand::CopyText(text) => Some(text.clone()),
        _ => None,
    });
    let copied = copied.expect("it is on the clipboard");
    go(&mut h, "6.5s");
    focus(&mut h);
    h.event(Event::Paste(copied.clone()));
    h.settle();
    let clips = film(&h).roles[0].clips.clone();
    assert_eq!(
        clips.last().map(|c| (c.clip.as_str(), c.at)),
        Some(("wave", 6.5))
    );
    h.click(Role::TreeItem, "Camera");
    h.event(Event::Paste(copied));
    h.settle();
    assert_eq!(film(&h).roles[2].clips.len(), 1);
    undo(&mut h);
    undo(&mut h);
    assert!(!h.state.screen.is_dirty());
    h.event(Event::Paste("a letter".to_owned()));
    h.settle();
    assert_eq!(
        h.state.screen.problem(),
        Some("there are no keys or items to paste")
    );
}

#[test]
fn keys_are_set_moved_and_shaped() {
    let folder = folder("keys", &scene());
    let mut h = open(&folder);
    h.click(Role::Button, "Open Guard Position");
    h.settle();
    let x = |h: &Screen| {
        let keys = film(h).roles[0].moves.position[0].0.clone();
        keys.iter()
            .map(|key| (key.at, key.value))
            .collect::<Vec<_>>()
    };
    // Where nothing is, a double click adds what the curve says there.
    let name = "Guard Position X";
    let place = at(&h, name, 3.0);
    h.double_click_at(place);
    h.settle();
    assert_eq!(x(&h).len(), 4);
    let new = x(&h)[2];
    assert!(
        close(new.0.into(), 3.0) && (5.0..7.0).contains(&new.1),
        "{new:?}"
    );
    undo(&mut h);
    // A number at the playhead becomes a key.
    go(&mut h, "1s");
    fill(&mut h, name, "7");
    assert_eq!(x(&h), [(0.0, 0.0), (1.0, 7.0), (2.0, 4.0), (4.0, 8.0)]);
    // It is moved with the mouse.
    let place = at(&h, name, 1.0);
    let unit = scale(&h) as f32;
    h.drag(place, place + vec2(unit * 0.5, 0.0));
    assert_eq!(x(&h)[1], (1.5, 7.0));
    // Keys of the chosen track, one after the other, and how they go on.
    h.key(Key::Num3);
    h.settle();
    assert_eq!(film(&h).roles[0].moves.position[0].0[1].ease, Ease::Hold);
    h.key(Key::Num2);
    h.settle();
    assert_eq!(film(&h).roles[0].moves.position[0].0[1].ease, Ease::Linear);
    h.key(Key::Delete);
    h.settle();
    assert_eq!(x(&h).len(), 3);
}

#[test]
fn curves_are_pulled_by_keys_and_handles() {
    let folder = folder("curves", &scene());
    let mut h = open(&folder);
    h.click(Role::Button, "Open Guard Position");
    h.settle();
    h.click(Role::TreeItem, "Guard Position X");
    h.key(Key::C);
    h.settle();
    let x = |h: &Screen| film(h).roles[0].moves.position[0].0.clone();
    let key = |h: &Screen, at: &str| bar(h, &format!("Guard Position X Curve Key {at}"));
    let middle = key(&h, "00:00:02:00").rect.center();
    h.drag(middle, middle + vec2(0.0, -40.0));
    h.settle();
    let now = x(&h)[1];
    assert!(now.value > 4.5 && now.at == 2.0, "{now:?}");
    assert_eq!(h.state.screen.undo_label(), Some("Move Keys"), "one step");
    undo(&mut h);
    assert_eq!(x(&h)[1].value, 4.0);
    // Handles of a chosen key, by hand.
    h.click_at(middle);
    h.key(Key::Num4);
    h.settle();
    assert!(matches!(x(&h)[1].ease, Ease::Free { .. }));
    let handles: Vec<Node> = (h.nodes().iter())
        .filter(|node| node.name.starts_with("Guard Position X Handle"))
        .cloned()
        .collect();
    assert_eq!(handles.len(), 2, "{}", h.tree_text());
    let before = x(&h)[1].ease;
    let place = handles[1].rect.center();
    h.drag(place, place + vec2(10.0, -30.0));
    h.settle();
    let Ease::Free { leave, .. } = x(&h)[1].ease else {
        panic!("{:?}", x(&h)[1])
    };
    assert_ne!(x(&h)[1].ease, before);
    assert!(leave.slope > 2.0, "{leave:?}");
    undo(&mut h);
    assert_eq!(x(&h)[1].ease, before);
}

#[test]
fn what_is_moved_in_the_level_becomes_keys() {
    let folder = folder("record", &scene());
    let mut h = open(&folder);
    go(&mut h, "1s");
    let to = |x: f32| Place {
        position: [x, 0.0, 9.0],
        ..Place::default()
    };
    // Without being asked, nothing is keyed.
    h.state.level.carry("Guard", to(3.0), 1);
    h.settle();
    assert!(!h.state.screen.is_dirty());
    focus(&mut h);
    h.key(Key::R);
    h.settle();
    assert!(h.state.level.recording);
    for x in [3.0, 4.0, 5.0] {
        h.state.level.carry("Guard", to(x), 2);
        h.frame();
    }
    h.settle();
    let keys = |h: &Screen, axis: usize| {
        let keys = film(h).roles[0].moves.position[axis].0.clone();
        keys.iter()
            .map(|key| (key.at, key.value))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        keys(&h, 0),
        [(0.0, 0.0), (1.0, 5.0), (2.0, 4.0), (4.0, 8.0)]
    );
    assert_eq!(keys(&h, 1), [(0.0, 0.0)], "it is not higher than before");
    assert_eq!(keys(&h, 2), [(0.0, 1.0), (1.0, 9.0), (4.0, 3.0)]);
    assert_eq!(h.state.screen.undo_label(), Some("Move Guard"));
    // The whole way was one step, and the next one is another.
    h.state.level.carry("Guard", to(6.0), 3);
    h.settle();
    assert_eq!(keys(&h, 0)[1], (1.0, 6.0));
    undo(&mut h);
    assert_eq!(keys(&h, 0)[1], (1.0, 5.0));
    undo(&mut h);
    assert!(!h.state.screen.is_dirty());
    // Somebody without any keys gets a whole position.
    h.state.level.carry("Camera", to(1.0), 4);
    h.settle();
    let camera = &film(&h).roles[2].moves;
    assert!(camera.position.iter().all(|curve| curve.0.len() == 1));
    assert!(
        camera
            .turn
            .iter()
            .chain(&camera.size)
            .all(|curve| curve.0.is_empty())
    );
}

#[test]
fn roles_are_made_from_the_level() {
    let folder = folder("roles", &scene());
    let mut h = open(&folder);
    h.click(Role::Button, "Add");
    h.click(Role::MenuItem, "Role…");
    h.settle();
    assert!(
        h.try_find(Role::CheckBox, "Guard").is_none(),
        "that one plays already"
    );
    h.click(Role::CheckBox, "Door");
    h.click(Role::CheckBox, "New soldier");
    h.click(Role::Button, "Add Role");
    h.settle();
    let names: Vec<String> = film(&h)
        .roles
        .iter()
        .map(|role| role.name.clone())
        .collect();
    assert_eq!(names[3..], ["Door", "soldier"], "{names:?}");
    assert_eq!(film(&h).roles[4].spawn.as_deref(), Some("soldier"));
    assert_eq!(
        h.state.level.cast.get("Door"),
        Some(&Some("Door".to_owned()))
    );
    // Its place becomes a key.
    h.click(Role::TreeItem, "Door");
    go(&mut h, "2s");
    h.click(Role::TreeItem, "Door");
    h.key(Key::S);
    h.settle();
    assert_eq!(film(&h).roles[3].moves.position[0].0[0].at, 2.0);
    // A camera from the view, and the cut to it.
    h.click(Role::Button, "Add");
    h.click(Role::MenuItem, "Camera From This View");
    h.settle();
    let now = film(&h);
    let camera = now.roles.last().unwrap();
    assert_eq!(
        camera.moves.position.each_ref().map(|c| c.0[0].value),
        [1.0, 2.0, 3.0]
    );
    assert_eq!(
        now.cuts.last().and_then(|cut| cut.camera.as_ref()),
        Some(&camera.name)
    );
    let played = h.state.level.cast.get(&camera.name).cloned().flatten();
    assert!(played.is_some_and(|thing| h.state.level.things.contains_key(&thing)));
}

#[test]
fn tracks_are_switched_off_locked_and_put_in_folders() {
    let folder = folder("tracks", &scene());
    let mut h = open(&folder);
    h.click(Role::Button, "Turn Off Guard Clips");
    h.settle();
    let sequence = h.state.screen.sequence().unwrap().clone();
    assert!(sequence.part("Guard", 1.0).clips.is_empty());
    h.click(Role::Button, "Turn On Guard Clips");
    h.click(Role::Button, "Lock Guard Clips");
    h.settle();
    let from = bar(&h, "Guard Clip wave").rect.center();
    h.drag(from, from + vec2(60.0, 0.0));
    assert_eq!(film(&h).roles[0].clips[1].at, 4.0, "it is locked");
    h.click(Role::Button, "Unlock Guard Clips");
    h.click(Role::TreeItem, "Guard");
    h.hold(Modifiers::CTRL);
    h.click(Role::TreeItem, "Lamp");
    h.hold(Modifiers::NONE);
    h.key_with(Modifiers::CTRL, Key::G);
    h.settle();
    h.type_text("Yard");
    h.key(Key::Enter);
    h.settle();
    let folders: Vec<String> = film(&h)
        .roles
        .iter()
        .map(|role| role.folder.clone())
        .collect();
    assert_eq!(folders, ["Yard", "Yard", ""]);
    assert!(h.try_find(Role::TreeItem, "Folder Yard").is_some());
}

#[test]
fn it_saves_and_notices_other_programs() {
    let folder = folder("file", &scene());
    let mut h = open(&folder);
    let file = folder.0.join(PATH);
    h.click(Role::ListBoxOption, "Mark open");
    h.key(Key::Delete);
    h.settle();
    assert!(h.state.screen.is_dirty());
    h.state.screen.save().unwrap();
    h.settle();
    assert!(!h.state.screen.is_dirty());
    let saved = SequenceDef::from_json(&fs::read_to_string(&file).unwrap()).unwrap();
    assert!(saved.marks.is_empty());
    // Another program changes it, and nothing here is lost by that.
    let mut other = saved;
    other.length = 12.0;
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(&file, other.to_json().unwrap()).unwrap();
    h.state.screen.refresh();
    h.wait(2.0);
    assert_eq!(film(&h).length, 10.0, "only when somebody says so");
    h.click(Role::Button, "Read Again");
    h.settle();
    assert_eq!(film(&h).length, 12.0, "{}", h.tree_text());
    // A mistake in the file of a shot is said, and the old one goes on.
    fs::write(folder.0.join("scenes/end.bsseq"), "{").unwrap();
    h.state.screen.refresh();
    h.wait(2.0);
    assert!(
        h.state
            .screen
            .problem()
            .is_some_and(|why| why.contains("end.bsseq"))
    );
}

#[test]
fn time_is_zoomed_at_the_pointer() {
    let folder = folder("zoom", &scene());
    let mut h = open(&folder);
    let before = (scale(&h), at(&h, "Guard", 4.0));
    h.move_to(before.1);
    h.hold(Modifiers::CTRL);
    h.wheel(vec2(0.0, 1.0));
    h.hold(Modifiers::NONE);
    h.settle();
    let clip = bar(&h, "Guard Clip wave").rect;
    assert!(clip.width() > (before.0 * 2.0) as f32 * 1.05, "{clip:?}");
    assert!(
        (clip.left() - before.1.x).abs() < 1.5,
        "the time under the pointer stays"
    );
    h.move_to(before.1);
    h.button(PointerButton::Middle, true);
    h.move_to(before.1 + vec2(-50.0, 0.0));
    h.button(PointerButton::Middle, false);
    h.settle();
    let moved = bar(&h, "Guard Clip wave").rect;
    assert!((moved.left() - clip.left() + 50.0).abs() < 1.5);
    focus_and(&mut h, Key::A);
    assert!((scale(&h) - before.0).abs() < 0.5, "everything shows again");
}

fn focus_and(h: &mut Screen, key: Key) {
    let tree = track(h, "Black Bars").rect;
    h.click_at(tree.right_center() + vec2(60.0, 0.0));
    h.key(key);
    h.settle();
}

#[test]
fn a_shot_is_opened_by_a_double_click() {
    let folder = folder("shot", &scene());
    let mut h = open(&folder);
    let shot = bar(&h, "Shot end").rect.center();
    h.double_click_at(shot);
    h.settle();
    assert_eq!(
        h.state.screen.take_wanted().as_deref(),
        Some("scenes/end.bsseq")
    );
}

/// Shows frames, as long as the engine plays this many seconds of sound, and says how loud that is.
fn loudness(h: &mut Screen, seconds: f64) -> f32 {
    let mut most = 0.0_f32;
    for _ in 0..(seconds * 60.0).round() as usize {
        h.frame();
        if let Some(engine) = h.state.screen.engine() {
            let sound = engine.render_frames(800).unwrap();
            most = sound
                .iter()
                .fold(most, |most, sample| most.max(sample.abs()));
        }
    }
    most
}

#[test]
fn sounds_are_heard_while_it_plays_and_while_the_playhead_is_dragged() {
    let folder = folder("sounds", &scene());
    let mut h = open(&folder);
    // From the middle of the sound, which is from 1 to 2.
    go(&mut h, "1.5s");
    h.click(Role::Button, "Play");
    assert!(loudness(&mut h, 0.3) > 0.05);
    assert_eq!(h.state.screen.heard(), 1);
    loudness(&mut h, 0.4);
    assert_eq!(h.state.screen.heard(), 0, "it is over");
    assert!(loudness(&mut h, 0.1) < 1e-3);
    h.click(Role::Button, "Pause");

    let ruler = h.find(Role::Slider, "Playhead").rect;
    let on = |h: &Screen, time| pos2(at(h, "Guard", time).x, ruler.bottom() - 4.0);
    let (first, last) = (on(&h, 1.2), on(&h, 3.0));
    h.move_to(first);
    h.button(PointerButton::Primary, true);
    assert!(loudness(&mut h, 0.1) > 0.05, "a moment of it is heard");
    // Then it is quiet until it goes on.
    loudness(&mut h, 0.2);
    assert!(loudness(&mut h, 0.2) < 1e-3);
    let next = on(&h, 1.6);
    h.move_to(next);
    assert!(loudness(&mut h, 0.1) > 0.05);
    h.move_to(last);
    loudness(&mut h, 0.2);
    assert!(loudness(&mut h, 0.1) < 1e-3, "nothing is there");
    h.button(PointerButton::Primary, false);
    assert_eq!(h.state.screen.problem(), None);
}

#[test]
fn events_of_a_bank_begin_in_the_middle_too() {
    let mut def = scene();
    // The second half of a tone of a second, from 1 to 1.5.
    def.sounds[0].sound = "../sounds/main.bsbank".to_owned();
    def.sounds[0].event = Some("ring".to_owned());
    def.sounds[0].start = 0.5;
    let folder = folder("bank", &def);
    let mut h = open_with(&folder, [1280.0, 900.0], 1.0);
    go(&mut h, "1.3s");
    h.click(Role::Button, "Play");
    // The bank and its files are read on another thread.
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while h.state.screen.heard() == 0 {
        assert!(std::time::Instant::now() < end, "{}", h.tree_text());
        std::thread::sleep(std::time::Duration::from_millis(5));
        h.click(Role::Button, "Pause");
        go(&mut h, "1.3s");
        h.click(Role::Button, "Play");
    }
    assert!(loudness(&mut h, 0.1) > 0.05);
    loudness(&mut h, 0.2);
    assert!(loudness(&mut h, 0.3) < 1e-3, "its file is over at 1.5");
    h.click(Role::Button, "Pause");

    let ruler = h.find(Role::Slider, "Playhead").rect;
    let on = |h: &Screen, time| pos2(at(h, "Guard", time).x, ruler.bottom() - 4.0);
    let (first, last) = (on(&h, 1.2), on(&h, 1.8));
    h.move_to(first);
    h.button(PointerButton::Primary, true);
    assert!(loudness(&mut h, 0.1) > 0.05, "a moment of it is heard");
    loudness(&mut h, 0.2);
    assert!(loudness(&mut h, 0.2) < 1e-3);
    h.move_to(last);
    assert!(loudness(&mut h, 0.2) < 1e-3, "its file is over there");
    h.button(PointerButton::Primary, false);
    assert_eq!(h.state.screen.problem(), None);
}

#[test]
fn sounds_that_are_switched_off_are_silent() {
    let mut def = scene();
    def.off = vec![Track::Sounds];
    let folder = folder("silent", &def);
    let mut h = open(&folder);
    go(&mut h, "0.9s");
    h.click(Role::Button, "Play");
    assert!(loudness(&mut h, 0.6) < 1e-3);
    h.click(Role::Button, "Pause");
    h.click(Role::Button, "Turn On Sounds");
    go(&mut h, "0.9s");
    h.click(Role::Button, "Play");
    assert!(loudness(&mut h, 0.6) > 0.05);
}

/// Items of the first role, as name, beginning and end.
fn clips(h: &Screen) -> Vec<(String, f32, f32)> {
    let film = film(h);
    let clips = film.roles[0].clips.iter();
    clips
        .map(|clip| (clip.clip.clone(), clip.at, clip.end()))
        .collect()
}

#[test]
fn what_follows_can_go_along_or_make_way() {
    let folder = folder("others", &scene());
    let mut h = open(&folder);
    let unit = scale(&h) as f32;
    let named = |h: &Screen, all: &[(&str, f32, f32)]| {
        let now = clips(h);
        assert_eq!(now.len(), all.len(), "{now:?}");
        for (one, (name, from, to)) in now.iter().zip(all) {
            let near = (one.1 - from).abs() < 0.02 && (one.2 - to).abs() < 0.02;
            assert!(one.0 == *name && near, "{now:?} instead of {all:?}");
        }
    };
    focus(&mut h);
    // Walk is from 0 to 3, wave from 4 to 6.
    h.key_with(Modifiers::CTRL, Key::Num2);
    let edge = |h: &Screen| {
        let rect = bar(h, "Guard Clip walk").rect;
        pos2(rect.right() - 2.0, rect.center().y)
    };
    let from = edge(&h);
    h.drag(from, from + vec2(unit, 0.0));
    named(&h, &[("walk", 0.0, 4.0), ("wave", 5.0, 7.0)]);
    undo(&mut h);
    named(&h, &[("walk", 0.0, 3.0), ("wave", 4.0, 6.0)]);
    h.key_with(Modifiers::CTRL, Key::Num3);
    // Undoing chose both, for both had changed.
    h.click(Role::ListBoxOption, "Guard Clip walk");
    let from = edge(&h);
    h.drag(from, from + vec2(unit * 2.0, 0.0));
    named(&h, &[("walk", 0.0, 5.0), ("wave", 5.0, 6.0)]);
    undo(&mut h);
    h.key_with(Modifiers::CTRL, Key::Num1);
    h.click(Role::ListBoxOption, "Guard Clip walk");
    h.key_with(Modifiers::CTRL, Key::Delete);
    named(&h, &[("wave", 1.0, 3.0)]);
    assert_eq!(h.state.screen.undo_label(), Some("Delete and Close"));
}

#[test]
fn curves_can_be_compared_with_how_they_were() {
    let folder = folder("kept", &scene());
    let mut h = open(&folder);
    h.click(Role::Button, "Open Guard Position");
    h.settle();
    let row = track(&h, "Guard Position X").rect.center();
    h.click_at(row);
    h.key(Key::C);
    h.settle();
    h.state.screen.command("keep_curves");
    h.settle();
    let before = film(&h).roles[0].moves.position[0].clone();
    go(&mut h, "1s");
    fill(&mut h, "Guard Position X", "9");
    let after = film(&h).roles[0].moves.position[0].clone();
    assert_ne!(before, after);
    h.state.screen.command("swap_curves");
    h.settle();
    assert_eq!(film(&h).roles[0].moves.position[0], before);
    h.state.screen.command("swap_curves");
    h.settle();
    assert_eq!(film(&h).roles[0].moves.position[0], after);
    undo(&mut h);
    assert_eq!(film(&h).roles[0].moves.position[0], before, "it is a step");
}

#[test]
fn colours_and_switches_are_changed_as_such() {
    let mut def = scene();
    let lamp = def
        .roles
        .iter_mut()
        .find(|role| role.name == "Lamp")
        .unwrap();
    lamp.values = ["light.color", "visible"]
        .map(|of| ValueDef {
            of: of.to_owned(),
            parts: vec![Curve::default(); if of == "visible" { 1 } else { 3 }],
            ..ValueDef::default()
        })
        .to_vec();
    let folder = folder("switches", &def);
    let mut h = open(&folder);
    let of = |h: &Screen, of: &str| -> Vec<Vec<(f32, f32, Ease)>> {
        let def = film(h);
        let lamp = def.roles.iter().find(|role| role.name == "Lamp").unwrap();
        let value = lamp.values.iter().find(|value| value.of == of).unwrap();
        let keys = |curve: &Curve| curve.0.iter().map(|k| (k.at, k.value, k.ease)).collect();
        value.parts.iter().map(keys).collect()
    };
    if h.try_find(Role::TreeItem, "Lamp visible").is_none() {
        h.click(Role::TreeItem, "Lamp");
        h.key(Key::ArrowRight);
        h.settle();
    }
    go(&mut h, "1s");
    h.click(Role::TreeItem, "Lamp visible");
    h.settle();
    let switch = h.find(Role::CheckBox, "Lamp visible");
    assert_eq!(switch.toggled, Some(Toggled::True), "as the level has it");
    h.click(Role::CheckBox, "Lamp visible");
    h.settle();
    assert_eq!(of(&h, "visible"), [[(1.0, 0.0, Ease::Hold)]]);
    undo(&mut h);
    assert_eq!(of(&h, "visible"), [[]]);

    h.click(Role::TreeItem, "Lamp light.color");
    h.settle();
    h.click(Role::ColorWell, "Lamp light.color");
    h.settle();
    h.click(Role::TextInput, "Hex code");
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text("#ff0000");
    h.key(Key::Enter);
    h.settle();
    let now = of(&h, "light.color");
    assert_eq!(now, [1.0, 0.0, 0.0].map(|v| vec![(1.0, v, Ease::Smooth)]));
    h.key(Key::Escape);
    h.settle();
    undo(&mut h);
    assert_eq!(
        of(&h, "light.color"),
        [[], [], []],
        "one step for all three"
    );
}

#[test]
fn a_clip_says_what_is_around_it() {
    let folder = folder("fills", &scene());
    let mut h = open(&folder);
    h.click(Role::ListBoxOption, "Guard Clip walk");
    h.settle();
    let clip = |h: &Screen| film(h).roles[0].clips[0].clone();
    for (name, word) in [
        ("After It", "Stands Still"),
        ("Before It", "Goes On"),
        ("Shape of the Blend", "Late"),
    ] {
        h.click(Role::ComboBox, name);
        h.settle();
        h.click(Role::ListBoxOption, word);
        h.settle();
    }
    let now = clip(&h);
    assert_eq!((now.after, now.before), (Fill::Stay, Fill::On));
    assert_eq!(now.blend, Blend::Late);
    // The two halves have nothing between them to fill.
    go(&mut h, "1s");
    h.click(Role::ListBoxOption, "Guard Clip walk");
    h.key_with(Modifiers::CTRL, Key::Slash);
    h.settle();
    let clips = film(&h).roles[0].clips.clone();
    let fills: Vec<_> = clips.iter().map(|c| (c.before, c.after)).collect();
    let none = Fill::Nothing;
    assert_eq!(fills, [(Fill::On, none), (none, Fill::Stay), (none, none)]);
    for _ in 0..4 {
        undo(&mut h);
    }
    assert_eq!(film(&h), scene());
}

#[test]
fn a_line_can_be_a_text_of_the_languages() {
    let folder = folder("keyed-line", &scene());
    let mut h = open(&folder);
    let line = |h: &Screen| film(h).lines[0].clone();
    let live = |key: &str| words::live(key, &BTreeMap::new());
    let choose = |h: &mut Screen, slot: &str, key: &str| {
        h.click(Role::ComboBox, slot);
        h.frame();
        h.type_text(key);
        h.key(Key::Enter);
        h.settle();
    };
    h.click(Role::ListBoxOption, "Line Halt");
    choose(&mut h, "Text Key", "guard.halt");
    assert_eq!(line(&h).text, live("guard.halt"));
    // The timeline says which one it is, and nobody types over it.
    bar(&h, "Line guard.halt");
    assert!(h.try_find(Role::TextInput, "Text").is_none());
    choose(&mut h, "Name Key", "guard");
    assert_eq!(line(&h).who, Some(live("guard")));
    h.state.screen.save().unwrap();
    let file = fs::read_to_string(folder.0.join(PATH)).unwrap();
    assert!(file.contains(r#""key": "guard.halt""#), "{file}");
    // Without the key the words of the source stay.
    h.click(Role::Button, "Clear Text Key");
    h.settle();
    assert_eq!(line(&h).text, "Halt! Who goes there?");
    undo(&mut h);
    assert_eq!(line(&h).text, live("guard.halt"));
}

#[test]
fn sounds_come_from_their_roles() {
    let heard = |name: &str, away: f32| {
        let mut def = scene();
        def.sounds[0].from = Some("Guard".to_owned());
        def.roles[0].moves.position = [away, 2.0, 3.0].map(Curve::constant);
        let folder = folder(name, &def);
        let mut h = open(&folder);
        go(&mut h, "1.2s");
        h.click(Role::Button, "Play");
        loudness(&mut h, 0.3)
    };
    let (near, far, gone) = (heard("near", 2.0), heard("far", 20.0), heard("gone", 60.0));
    assert!(
        near > 0.05 && far < near * 0.7 && far > 0.0,
        "{near}, {far}"
    );
    assert!(gone < near * 0.01, "{gone}");
}
