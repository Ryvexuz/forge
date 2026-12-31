//! The effect editor, used through mouse and keyboard only.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use effect_screen::{Chosen, EffectScreen, Moves};
use studio_ui::accesskit::Role;
use studio_ui::egui::RawInput;
use studio_ui::harness::Harness;
use studio_ui::{Key, Modifiers, vec2};
use vfx::{Blend, EffectDef, EmitterDef, Facing, READY_MADE, ReadyMade, Shape, When};

/// Not one of the ready-made effects, which change when they can look better.
const FIRE: &str = "fire of these tests";

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const PATH: &str = "effects/fire.bsfx";

/// A project with one of the ready-made effects and a picture.
fn folder(name: &str, effect: &str) -> Folder {
    let id = std::process::id();
    let to = std::env::temp_dir().join(format!("forge-effect-screen-{name}-{id}"));
    let _ = fs::remove_dir_all(&to);
    fs::create_dir_all(to.join("effects")).unwrap();
    fs::create_dir_all(to.join("textures")).unwrap();
    let text = match ReadyMade::named(effect) {
        Some(ready) => {
            ready.bring(&to.join("effects")).unwrap();
            ready.text
        }
        None => include_str!("fire.bsfx"),
    };
    fs::write(to.join(PATH), text).unwrap();
    fs::write(to.join("textures/broken one.png"), b"no picture").unwrap();
    Folder(to.canonicalize().unwrap())
}

type Screen = Harness<EffectScreen>;

fn open(folder: &Folder) -> Screen {
    let screen = EffectScreen::open(&folder.0, PATH).unwrap();
    let pictures = ["textures/broken one.png".to_owned()];
    let mut h = Harness::new([1280.0, 2400.0], screen, move |ui, screen| {
        screen.show(ui, &pictures, None);
    });
    h.frame();
    h
}

fn emitter<'a>(h: &'a Screen, name: &str) -> &'a EmitterDef {
    let all = &h.state.effect().emitters;
    all.iter()
        .find(|e| e.name == name)
        .unwrap_or_else(|| panic!("no {name}"))
}

fn fill(h: &mut Screen, role: Role, name: &str, value: &str) {
    let at = h.find(role, name).rect.center();
    h.double_click_at(at);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text(value);
    h.key(Key::Enter);
}

fn choose(h: &mut Screen, name: &str, option: &str) {
    h.click(Role::ComboBox, name);
    h.click(Role::ListBoxOption, option);
}

fn menu(h: &mut Screen, button: &str, item: &str) {
    h.click(Role::Button, button);
    h.click(Role::Button, item);
}

fn count(h: &Screen) -> usize {
    h.state.trial().running().unwrap().count()
}

#[test]
fn everything_shows_and_has_a_name() {
    for ready in READY_MADE {
        let folder = folder(&format!("names-{}", ready.name), ready.name);
        let mut h = open(&folder);
        assert_eq!(h.state.trial().problem, None);
        let names: Vec<String> = (h.state.effect().emitters.iter())
            .map(|e| e.name.clone())
            .collect();
        h.click(Role::Button, "Effect Settings");
        assert!(h.unnamed_controls().is_empty());
        for emitter in names {
            h.click(Role::Button, &format!("Emitter {emitter}"));
            assert_eq!(h.state.chosen(), &Chosen::Emitter(emitter.clone()));
            let unnamed = h.unnamed_controls();
            assert!(unnamed.is_empty(), "{}, {emitter}: {unnamed:?}", ready.name);
        }
        assert!(!h.state.is_dirty(), "looking changes nothing");
    }
}

#[test]
fn the_effect_burns_on_while_it_is_changed() {
    let folder = folder("burns", FIRE);
    let mut h = open(&folder);
    h.wait(1.0);
    let before = count(&h);
    assert!(before > 50, "{before}");
    // Fewer flames from now on, but those that are there stay.
    h.click(Role::Button, "Pause");
    let before = count(&h);
    fill(&mut h, Role::SpinButton, "Per second", "10");
    assert_eq!(emitter(&h, "flames").rate, 10.0);
    assert_eq!(count(&h), before);
    h.click(Role::Button, "Go On");
    h.wait(1.5);
    let then = count(&h);
    assert!(then < before - 30, "{then} of {before}");

    h.click(Role::Button, "Pause");
    let changes = h.state.trial().view.changes;
    h.wait(0.5);
    assert_eq!(h.state.trial().view.changes, changes, "nothing to draw");
    h.click(Role::Button, "One Step");
    assert!(h.state.trial().view.changes > changes);
    h.click(Role::Button, "Go On");

    // It ends, and after a moment it begins again.
    h.click(Role::Button, "Let It End");
    let mut least = usize::MAX;
    for _ in 0..60 {
        h.wait(0.1);
        least = least.min(count(&h));
    }
    assert_eq!(least, 0);
    assert!(count(&h) > 0);
}

#[test]
fn values_are_typed_dragged_and_undone() {
    let folder = folder("values", FIRE);
    let mut h = open(&folder);
    let before = h.state.effect().clone();
    fill(&mut h, Role::SpinButton, "Life least", "2");
    // The most cannot be less than the least.
    let life = emitter(&h, "flames").life;
    assert_eq!((life.0, life.1), (2.0, 2.0));
    h.state.command("undo");
    assert_eq!(*h.state.effect(), before);

    choose(&mut h, "Form", "Ring");
    assert!(matches!(emitter(&h, "flames").shape, Shape::Ring { radius, .. } if radius == 0.22));
    choose(&mut h, "Blending", "Transparent");
    assert_eq!(emitter(&h, "flames").look.blend, Blend::Alpha);
    choose(&mut h, "Faces", "Its Way");
    assert!(matches!(
        emitter(&h, "flames").look.facing,
        Facing::Velocity { .. }
    ));
    fill(&mut h, Role::SpinButton, "Stretches", "0.5");
    assert_eq!(
        emitter(&h, "flames").look.facing,
        Facing::Velocity { stretch: 0.5 }
    );

    // A curve: one drag is one step.
    let list = h.find(Role::ListBox, "Size over life").rect;
    let point = h
        .find_all(Role::ListBoxOption, "Point 2")
        .into_iter()
        .find(|node| list.contains(node.rect.center()));
    let from = point.unwrap().rect.center();
    let curve = emitter(&h, "flames").size_over.clone();
    h.drag(from, from + vec2(20.0, 15.0));
    let moved = emitter(&h, "flames").size_over.clone();
    assert!(moved.0[1].0 > curve.0[1].0 && moved.0[1].1 < curve.0[1].1);
    assert_eq!(h.state.undo_label(), Some("Size over life"));
    h.state.command("undo");
    assert_eq!(emitter(&h, "flames").size_over, curve);

    // Colours over the life.
    let bar = h.find(Role::ListBox, "Colour over life").rect;
    let stops = emitter(&h, "flames").color_over.0.len();
    h.double_click_at(bar.left_top() + vec2(bar.width() * 0.8, 8.0));
    assert_eq!(emitter(&h, "flames").color_over.0.len(), stops + 1);
    h.key(Key::Delete);
    assert_eq!(emitter(&h, "flames").color_over.0.len(), stops);
    assert_eq!(h.state.effect().emitters.len(), 3, "only the colour went");
}

#[test]
fn emitters_come_go_and_follow_each_other() {
    let folder = folder("emitters", FIRE);
    let mut h = open(&folder);
    menu(&mut h, "Add Emitter", "All of Campfire");
    assert_eq!(h.state.effect().emitters.len(), 6);
    assert_eq!(h.state.chosen(), &Chosen::Emitter("flames_2".to_owned()));
    assert!(folder.0.join("effects/flame.png").exists());
    let flames = emitter(&h, "flames_2").look.picture.clone();
    assert_eq!(flames.as_deref(), Some("flame.png"));
    for _ in 0..3 {
        h.state.command("delete");
    }
    assert_eq!(h.state.effect().emitters.len(), 3);

    menu(&mut h, "Add Emitter", "Soft Puffs");
    assert_eq!(h.state.chosen(), &Chosen::Emitter("puffs".to_owned()));
    choose(&mut h, "Begins", "Where embers Ends");
    let after = emitter(&h, "puffs").after.clone().unwrap();
    assert_eq!(
        (after.emitter.as_str(), after.when),
        ("embers", When::Ended)
    );
    // Its own rate says nothing any more.
    assert!(h.try_find(Role::SpinButton, "Per second").is_none());

    // A new name counts everywhere, and what somebody comes after stays.
    h.click(Role::Button, "Emitter embers");
    fill(&mut h, Role::TextInput, "Name", "glow");
    let after = emitter(&h, "puffs").after.clone().unwrap();
    assert_eq!(after.emitter, "glow");
    h.state.command("delete");
    assert_eq!(h.state.problem(), Some("`puffs` appears after `glow`"));
    assert_eq!(h.state.effect().emitters.len(), 4);
    fill(&mut h, Role::TextInput, "Name", "smoke");
    assert!(h.state.problem().unwrap().contains("two emitters"));

    // What was typed goes to the emitter it was typed for.
    let at = h.find(Role::TextInput, "Name").rect.center();
    h.double_click_at(at);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text("coals");
    h.click(Role::Button, "Emitter smoke");
    h.frame();
    assert_eq!(h.state.chosen(), &Chosen::Emitter("smoke".to_owned()));
    assert_eq!(
        emitter(&h, "puffs").after.as_ref().unwrap().emitter,
        "coals"
    );
    emitter(&h, "smoke");
}

#[test]
fn an_emitter_gets_everything_there_is_to_add() {
    let folder = folder("parts", "Rain");
    fs::write(
        folder.0.join(PATH),
        EffectDef {
            warm_up: 0.0,
            emitters: vec![EmitterDef::new("plain")],
        }
        .to_json()
        .unwrap(),
    )
    .unwrap();
    let mut h = open(&folder);
    for part in ["Turbulence", "Swirl", "Collisions", "Trail", "Light"] {
        menu(&mut h, "Add to Emitter", part);
        assert_eq!(h.state.problem(), None);
    }
    assert!(h.try_find(Role::Button, "Add to Emitter").is_none());
    h.click(Role::Button, "Add Burst");
    fill(&mut h, Role::SpinButton, "Particles most", "44");
    let now = emitter(&h, "plain").clone();
    assert!(now.turbulence.is_some() && now.drag == 1.0 && now.swirl.is_some());
    assert!(now.hits.is_some() && now.trail.is_some() && now.lamp.is_some());
    assert_eq!(now.bursts[0].count.1, 44.0);
    h.wait(0.5);
    assert!(count(&h) > 20);
    assert!(
        h.unnamed_controls().is_empty(),
        "{:?}",
        h.unnamed_controls()
    );

    // What moves along cannot hit anything, and somebody says so.
    h.click(Role::CheckBox, "Attached");
    assert!(h.state.problem().unwrap().contains("cannot hit"));
    assert!(!emitter(&h, "plain").local);
    for part in [
        "Turbulence",
        "Swirl",
        "Collisions",
        "Trail",
        "Light",
        "Burst 1",
    ] {
        h.click(Role::Button, &format!("Remove {part}"));
    }
    let now = emitter(&h, "plain");
    assert!(now.turbulence.is_none() && now.swirl.is_none() && now.hits.is_none());
    assert!(now.trail.is_none() && now.lamp.is_none() && now.bursts.is_empty());
}

#[test]
fn pictures_are_named_from_the_folder_of_the_effect() {
    let folder = folder("pictures", "Dust");
    let mut h = open(&folder);
    choose(&mut h, "Picture", "broken one.png");
    let look = &h.state.effect().emitters[0].look;
    assert_eq!(
        look.picture.as_deref(),
        Some("../textures/broken%20one.png")
    );
    let end = Instant::now() + Duration::from_secs(30);
    h.frame();
    while h.state.trial().waiting() {
        assert!(Instant::now() < end, "waited too long for the picture");
        std::thread::sleep(Duration::from_millis(5));
        h.frame();
    }
    let problem = h.state.trial().problem.clone().unwrap();
    assert!(problem.contains("textures/broken one.png"), "{problem}");
    // The particles go on as dots. The dust is gone after a second and comes again half a second
    // later. How far it is by now depends on how long the picture took.
    let comes = (0..20).any(|_| {
        h.wait(0.1);
        count(&h) > 0
    });
    assert!(comes);
    fill(&mut h, Role::SpinButton, "Columns", "4");
    choose(&mut h, "Shows images", "At a Rate");
    h.click(Role::Button, "Reset Picture");
    let look = &h.state.effect().emitters[0].look;
    assert_eq!((look.picture.as_deref(), look.grid), (None, [1, 1]));
    assert_eq!(h.state.problem(), None);
}

#[test]
fn one_emitter_can_be_looked_at_alone_and_the_effect_can_move() {
    let folder = folder("alone", FIRE);
    let mut h = open(&folder);
    let shown = |h: &Screen| {
        let running = h.state.trial().running().unwrap();
        let mut names = Vec::new();
        for batch in running.batches() {
            let mut all = Vec::new();
            batch.draw(1.0, &mut all, |p| p.color[3]);
            if all.iter().any(|opacity| *opacity > 0.0) {
                names.push(batch.emitter().name.clone());
            }
        }
        names
    };
    h.wait(0.3);
    assert_eq!(shown(&h).len(), 3);
    h.click(Role::Button, "Hide smoke");
    assert_eq!(shown(&h), ["flames", "embers"]);
    h.click(Role::Button, "Emitter embers");
    h.state.command("alone");
    h.frame();
    assert_eq!(shown(&h), ["embers"]);
    h.state.command("alone");
    h.frame();
    assert_eq!(shown(&h).len(), 3);
    // The keys work on the emitter that is chosen.
    h.key(Key::H);
    assert_eq!(shown(&h), ["flames", "smoke"]);
    assert!(!h.state.is_dirty(), "none of that is in the file");

    choose(&mut h, "Moves", "Back and Forth");
    assert_eq!(h.state.trial().setting.moves, Moves::BackAndForth);
    h.wait(1.0);
    assert!(h.state.trial().running().unwrap().place().position.x.abs() > 0.1);
}

#[test]
fn a_new_effect_is_saved_and_read_again() {
    let folder = folder("new", "Dust");
    effect_screen::create(&folder.0, "effects/new.bsfx").unwrap();
    let again = effect_screen::create(&folder.0, "effects/new.bsfx");
    assert!(again.unwrap_err().contains("already there"));
    let mut screen = EffectScreen::open(&folder.0, "effects/new.bsfx").unwrap();
    screen.choose(Chosen::Effect);
    let mut h = Harness::new([1000.0, 700.0], screen, |ui, screen| {
        screen.show(ui, &[], None);
    });
    h.frame();
    fill(&mut h, Role::SpinButton, "Warm-up", "2.5");
    assert!(h.state.is_dirty());
    h.state.save().unwrap();
    assert!(!h.state.is_dirty());
    let text = fs::read_to_string(folder.0.join("effects/new.bsfx")).unwrap();
    assert_eq!(EffectDef::from_json(&text).unwrap(), *h.state.effect());
    assert_eq!(h.state.effect().warm_up, 2.5);
}

/// Writes the window to a folder, for people to look at.
fn picture(h: &Screen, name: &str) {
    if let Some(folder) = std::env::var_os("EFFECT_SCREEN_PICTURES") {
        let path = PathBuf::from(folder).join(format!("{name}.png"));
        fs::write(path, h.image().encode_png().unwrap()).unwrap();
    }
}

#[test]
fn little_room_is_enough() {
    let folder = folder("narrow", FIRE);
    let mut h = open(&folder);
    for (width, least) in [(1000.0, 400.0), (800.0, 480.0), (640.0, 320.0)] {
        h.resize([width, 760.0]);
        h.wait(0.5);
        picture(&h, &format!("effect-{width}"));
        let view = h.find(Role::Canvas, "Effect").rect;
        assert!(view.width() >= least, "{width}: {view}");
        assert!(view.height() > 400.0, "{width}: {view}");
        assert!(view.right() <= width, "{width}: {view}");
        for button in ["Pause", "One Step", "Let It End"] {
            let rect = h.find(Role::Button, button).rect;
            assert!(
                view.left() <= rect.left() && rect.right() <= view.right(),
                "{width}: {button} {rect}"
            );
        }
        for name in ["embers", "flames"] {
            h.click(Role::Button, &format!("Emitter {name}"));
            assert_eq!(h.state.chosen(), &Chosen::Emitter(name.to_owned()));
        }
        assert!(h.try_find(Role::SpinButton, "Per second").is_some());
        assert!(h.unnamed_controls().is_empty());
    }
    assert!(!h.state.is_dirty(), "looking changes nothing");
}

/// Nothing is drawn for a person who works in another window.
#[test]
fn the_effect_stands_still_while_nobody_works_in_studio() {
    let folder = folder("rest", FIRE);
    let mut h = open(&folder);
    let mut time = 1000.0;
    let mut changes = |h: &mut Screen, focused: bool| {
        let before = h.state.trial().view.changes;
        for _ in 0..60 {
            time += 0.1;
            h.frame_with(RawInput {
                time: Some(time),
                predicted_dt: 0.1,
                focused,
                ..RawInput::default()
            });
        }
        h.state.trial().view.changes - before
    };
    let short = changes(&mut h, false);
    assert!(short > 0, "what is new shows even if nobody is there");
    assert_eq!(changes(&mut h, false), 0);
    assert!(changes(&mut h, true) > short);
    assert_eq!(changes(&mut h, false), 0);
}
