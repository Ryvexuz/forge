//! The decal editor, used through mouse and keyboard only.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use decal_screen::{DecalScreen, Lies};
use decals::{DecalDef, READY_MADE};
use studio_ui::accesskit::Role;
use studio_ui::harness::Harness;
use studio_ui::{Key, Modifiers};

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const PATH: &str = "decals/hole.bsdecal";

/// A project with a new decal and a picture.
fn folder(name: &str) -> Folder {
    let id = std::process::id();
    let to = std::env::temp_dir().join(format!("forge-decal-screen-{name}-{id}"));
    let _ = fs::remove_dir_all(&to);
    fs::create_dir_all(to.join("decals")).unwrap();
    fs::create_dir_all(to.join("textures")).unwrap();
    decal_screen::create(&to, PATH).unwrap();
    fs::write(to.join("textures/broken one.png"), b"no picture").unwrap();
    Folder(to.canonicalize().unwrap())
}

type Screen = Harness<DecalScreen>;

fn open(folder: &Folder) -> Screen {
    let screen = DecalScreen::open(&folder.0, PATH).unwrap();
    let pictures = ["textures/broken one.png".to_owned()];
    let mut h = Harness::new([1280.0, 1800.0], screen, move |ui, screen| {
        screen.show(ui, &pictures, None);
    });
    h.frame();
    h
}

fn fill(h: &mut Screen, name: &str, value: &str) {
    let at = h.find(Role::SpinButton, name).rect.center();
    h.double_click_at(at);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text(value);
    h.key(Key::Enter);
}

fn choose(h: &mut Screen, name: &str, option: &str) {
    h.click(Role::ComboBox, name);
    h.click(Role::ListBoxOption, option);
}

#[test]
fn everything_shows_and_little_room_is_enough() {
    let folder = folder("names");
    let mut h = open(&folder);
    assert_eq!(h.state.trial().problem, None);
    for (width, least) in [(1280.0, 500.0), (800.0, 400.0), (640.0, 300.0)] {
        h.resize([width, 760.0]);
        h.wait(0.5);
        let view = h.find(Role::Canvas, "Decal").rect;
        assert!(view.width() >= least, "{width}: {view}");
        assert!(view.right() <= width, "{width}: {view}");
        let unnamed = h.unnamed_controls();
        assert!(unnamed.is_empty(), "{width}: {unnamed:?}");
        assert!(h.try_find(Role::SpinButton, "Columns").is_some());
    }
    assert!(!h.state.is_dirty(), "looking changes nothing");
}

#[test]
fn what_is_set_shows_and_is_saved() {
    let folder = folder("set");
    let mut h = open(&folder);
    let changes = h.state.trial().view.changes;
    fill(&mut h, "Width", "0.5");
    fill(&mut h, "Height", "0.25");
    fill(&mut h, "Columns", "4");
    fill(&mut h, "Roughness", "20");
    fill(&mut h, "Stays", "30");
    fill(&mut h, "At most", "12");
    fill(&mut h, "On top of others", "-3");
    h.click(Role::CheckBox, "On characters");
    let on = DecalDef::default().on.characters;
    let decal = h.state.decal().clone();
    assert_eq!((decal.size, decal.grid), ([0.5, 0.25], [4, 1]));
    assert_eq!(decal.roughness, 0.2);
    assert_eq!((decal.seconds, decal.most, decal.order), (30.0, 12, -3));
    assert_eq!(decal.on.characters, !on);
    assert!(h.state.trial().view.changes > changes, "drawn again");
    let marks = h.state.trial().marks();
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0].place.scale, decal.sides(1.0));

    // On nothing at all is no decal.
    for name in ["On the world", "On characters", "On vehicles"] {
        let set = match name {
            "On the world" => h.state.decal().on.world,
            "On characters" => h.state.decal().on.characters,
            _ => h.state.decal().on.vehicles,
        };
        if set {
            h.click(Role::CheckBox, name);
        }
    }
    assert!(h.state.problem().is_some(), "{:?}", h.state.decal().on);
    assert_ne!(h.state.decal().on.bits(), 0);

    assert!(h.state.is_dirty());
    h.state.save().unwrap();
    assert!(!h.state.is_dirty());
    let text = fs::read_to_string(folder.0.join(PATH)).unwrap();
    assert_eq!(DecalDef::from_json(&text).unwrap(), *h.state.decal());
    let again = decal_screen::create(&folder.0, PATH);
    assert!(again.unwrap_err().contains("already there"));

    while let Some(step) = h.state.undo_label().map(str::to_owned) {
        h.state.command("undo");
        h.frame();
        assert_ne!(
            h.state.undo_label(),
            Some(step.as_str()),
            "{step} is undone"
        );
    }
    assert_eq!(*h.state.decal(), DecalDef::default());
}

#[test]
fn pictures_are_named_from_the_folder_of_the_decal() {
    let folder = folder("pictures");
    let mut h = open(&folder);
    choose(&mut h, "Colour picture", "broken one.png");
    let picture = |h: &Screen| h.state.decal().color.clone();
    let named = Some("../textures/broken%20one.png".to_owned());
    assert_eq!(picture(&h), named);
    let end = Instant::now() + Duration::from_secs(30);
    h.frame();
    while h.state.trial().waiting() {
        assert!(Instant::now() < end, "waited too long for the picture");
        std::thread::sleep(Duration::from_millis(5));
        h.frame();
    }
    let problem = h.state.trial().problem.clone().unwrap();
    assert!(problem.contains("textures/broken one.png"), "{problem}");
    h.click(Role::Button, "Reset Colour picture");
    assert_eq!(picture(&h), None);
    h.frame();
    assert_eq!(h.state.trial().problem, None);
}

#[test]
fn marks_and_a_track_can_be_tried() {
    let folder = folder("tried");
    let mut h = open(&folder);
    fill(&mut h, "Columns", "3");
    if !h.state.decal().turned {
        h.click(Role::CheckBox, "Turned at random");
    }
    let edits = h.state.revision();
    choose(&mut h, "Shows", "Many Marks");
    assert_eq!(h.state.trial().setting.lies, Lies::Many);
    let looks = |h: &Screen| -> Vec<_> {
        let marks = h.state.trial().marks();
        marks.iter().map(|m| (m.part, m.place.rotation)).collect()
    };
    let before = looks(&h);
    assert_eq!(before.len(), 25);
    assert!(before.iter().any(|(part, _)| *part != before[0].0));
    let view = h.find(Role::Canvas, "Decal").rect.center();
    h.click_at(view);
    h.key(Key::R);
    assert_ne!(looks(&h), before, "another one");

    choose(&mut h, "Shows", "A Track");
    assert!(h.state.trial().marks().is_empty());
    let tracks = h.state.trial().tracks();
    assert!(!tracks.is_empty());
    let width = h.state.decal().size[0];
    for track in &tracks {
        assert!(track.points.len() > 1);
        assert!(track.points.iter().all(|point| point.width == width));
    }
    // Points under a key never change.
    let key = tracks[0].key;
    drop(tracks);
    fill(&mut h, "Width", "0.1");
    let tracks = h.state.trial().tracks();
    assert_ne!(tracks[0].key, key);
    assert_eq!(tracks[0].points[0].width, 0.1);
    drop(tracks);
    h.click(Role::CheckBox, "Night");
    assert!(h.state.trial().setting.night);
    assert_eq!(
        h.state.revision(),
        edits + 1,
        "only the width is in the file"
    );
}

#[test]
fn a_ready_made_decal_is_one_step_and_brings_its_pictures() {
    let folder = folder("ready");
    let mut h = open(&folder);
    for ready in READY_MADE {
        h.click(Role::Button, ready.name);
        let end = Instant::now() + Duration::from_secs(30);
        h.frame();
        while h.state.trial().waiting() {
            assert!(Instant::now() < end, "waited too long for the pictures");
            std::thread::sleep(Duration::from_millis(5));
            h.frame();
        }
        assert_eq!(h.state.trial().problem, None, "{}", ready.name);
        let made = DecalDef::from_json(ready.text).unwrap();
        assert_eq!(*h.state.decal(), made, "{}", ready.name);
        for (file, _) in ready.pictures {
            assert!(folder.0.join("decals").join(file).exists(), "{file}");
        }
        assert_eq!(h.state.undo_label(), Some(ready.name));
        h.state.command("undo");
        h.frame();
        assert_eq!(*h.state.decal(), DecalDef::default());
    }
    assert!(!h.state.is_dirty());
}
