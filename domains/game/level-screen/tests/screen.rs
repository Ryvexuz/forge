//! The level editor, used through mouse and keyboard only.

use std::collections::HashMap;
use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use foundation::vec::DVec3;
use foundation::vec::Vec3;
use game_editor::commands::Step;
use game_editor::session::Session;
use level_screen::{Editor, LevelScreen, Request, ScreenOutput};
use live_link::level_document::{
    Air, Animation, Body, BreakPattern, Collider, Components, Content, Drive, Effect, Entity,
    Guide, Held, JointKind, LevelDocument, LightKind, Ragdoll, Shape, Sun, Terrain,
};
use reflect::command::Loose;
use studio_ui::accesskit::Role;
use studio_ui::egui::{Id, LayerId, RawInput, ViewportId, ViewportInfo};
use studio_ui::harness::Harness;
use studio_ui::{Key, Modifiers, PointerButton, Pos2, Rect, pos2, vec2};
use viewport_tools::Mode;

mod common;

use common::Folder;

struct State {
    screen: LevelScreen,
    out: ScreenOutput,
    requests: Vec<Request>,
}

type Screen = Harness<State>;

fn shown(session: Session) -> Screen {
    let state = State {
        screen: LevelScreen::new(session),
        out: ScreenOutput::default(),
        requests: Vec::new(),
    };
    let mut h = Harness::new([1440.0, 860.0], state, |ui, state| {
        state.out = state.screen.show(ui, None);
        state.requests.extend(state.out.request.clone());
    });
    until(&mut h, "the files", |h| {
        h.state.screen.session().loading() == 0 && !text(h).contains("looking for files")
    });
    h
}

fn open(folder: &Folder) -> Screen {
    shown(Session::open(&folder.level()).unwrap())
}

/// A new level in the folder of the example game.
fn new(folder: &Folder, level: LevelDocument) -> Screen {
    shown(Session::create(&folder.0.join("levels/new.bslevel"), level).unwrap())
}

fn until(h: &mut Screen, what: &str, done: impl Fn(&Screen) -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !done(h) {
        let late = Instant::now() > end;
        assert!(!late, "waited too long for {what}\n{}", h.tree_text());
        std::thread::sleep(Duration::from_millis(5));
        h.frame();
    }
    h.settle();
}

fn text(h: &Screen) -> String {
    h.tree_text()
}

fn view(h: &Screen) -> Rect {
    h.find(Role::Canvas, "3D view").rect
}

/// Where a place in the level shows in the window.
fn spot(h: &Screen, at: DVec3) -> Pos2 {
    let there = h.state.screen.viewport().view().unwrap().project(at);
    let [x, y] = there.expect("the place is in view");
    view(h).min + vec2(x as f32, y as f32)
}

fn place(h: &Screen, id: u64) -> DVec3 {
    let editor = &h.state.screen.session().editor;
    editor.world_matrix(id).cols[3].truncate()
}

fn chosen(h: &Screen) -> Vec<u64> {
    let editor = &h.state.screen.session().editor;
    editor.selection().iter().copied().collect()
}

fn level(h: &Screen) -> &LevelDocument {
    h.state.screen.session().editor.level()
}

fn ctrl() -> Modifiers {
    Modifiers::CTRL
}

fn pick_menu(h: &mut Screen, menu: &str, item: &str) {
    h.click(Role::MenuItem, menu);
    h.click(Role::MenuItem, item);
}

/// A folder of the project, scrolled to if the others leave no room for it.
fn folder_row(h: &mut Screen, name: &str) -> Pos2 {
    let tree = h.find(Role::TreeItem, "models").rect.center();
    h.move_to(tree);
    for _ in 0..20 {
        if let Some(row) = h.try_find(Role::TreeItem, name) {
            return row.rect.center();
        }
        h.wheel(vec2(0.0, -1.0));
    }
    panic!("no folder {name}\n{}", text(h));
}

/// The part in view of a file of the project, as soon as it shows.
fn tile(h: &mut Screen, name: &str) -> Pos2 {
    until(h, name, |h| h.try_find(Role::ListBoxOption, name).is_some());
    let grid = h.find(Role::ListBox, "Project files").rect;
    let tile = h.find(Role::ListBoxOption, name).rect.intersect(grid);
    assert!(tile.is_positive(), "{name} is scrolled away");
    tile.center()
}

/// Types into a field as a person does: click, replace, Enter.
fn fill(h: &mut Screen, role: Role, name: &str, value: &str) {
    let at = h.find(role, name).rect.center();
    h.double_click_at(at);
    h.key_with(ctrl(), Key::A);
    h.type_text(value);
    h.key(Key::Enter);
}

fn boxes() -> LevelDocument {
    let mut level = LevelDocument::new("Boxes");
    for (id, x) in [(1, -4.0), (2, 0.0), (3, 4.0)] {
        let entity = Entity::new(format!("Post {id}"), Default::default());
        level.entities.insert(id, entity.at([x, 0.0, 0.0]));
    }
    level
}

#[test]
fn everything_shows_and_every_control_has_a_name() {
    let folder = Folder::new("names");
    let mut h = open(&folder);
    let tree = text(&h);
    for name in ["Objects", "Project files", "Level"] {
        assert!(tree.contains(name), "no {name}\n{tree}");
    }
    assert_eq!(h.unnamed_controls().len(), 0, "{:?}", h.unnamed_controls());
    // Each object in turn, so that every kind of part shows once.
    let ids: Vec<u64> = h.state.screen.session().editor.objects().collect();
    for id in ids {
        h.state.screen.session_mut().editor.select([id]);
        h.settle();
        assert_eq!(h.unnamed_controls().len(), 0, "{:?}", h.unnamed_controls());
    }
    assert!(!h.state.screen.session().editor.is_dirty());
}

/// Panels keep the place that they get in the first run of the screen, so that one has to be right.
#[test]
fn the_view_has_its_place_from_the_first_run_on() {
    let folder = Folder::new("first-run");
    let screen = LevelScreen::new(Session::open(&folder.level()).unwrap());
    let runs: Vec<HashMap<Id, Rect>> = Vec::new();
    let mut h = Harness::new([1440.0, 860.0], (screen, runs), |ui, (screen, runs)| {
        screen.show(ui, None);
        runs.push(ui.ctx().viewport(|window| {
            let widgets = window.this_pass.widgets.get_layer(LayerId::background());
            widgets.map(|it| (it.id, it.rect)).collect()
        }));
    });
    h.settle();
    let at = h.find(Role::Canvas, "3D view").rect;
    let runs = &h.state.1;
    let last = runs.last().expect("shown");
    let (id, _) = (last.iter().find(|(_, rect)| **rect == at)).expect("the view is a widget");
    for (index, run) in runs.iter().enumerate() {
        assert_eq!(run.get(id), Some(&at), "run {index}");
    }
}

#[test]
fn a_click_selects_in_the_view_and_in_the_list() {
    let folder = Folder::new("select");
    let mut h = new(&folder, boxes());
    let at = spot(&h, place(&h, 2));
    h.click_at(at);
    assert_eq!(chosen(&h), [2]);
    let rows: Vec<_> = (h.nodes().iter())
        .filter(|node| node.role == Role::TreeItem && node.selected == Some(true))
        .map(|node| node.name.clone())
        .collect();
    assert_eq!(rows, ["Post 2"]);

    h.click(Role::TreeItem, "Post 3");
    assert_eq!(chosen(&h), [3]);
    h.key_with(ctrl(), Key::A);
    assert_eq!(chosen(&h), [1, 2, 3]);
    // Empty space selects nothing.
    let corner = view(&h).left_top() + vec2(6.0, 6.0);
    h.slow_click_at(corner);
    assert!(chosen(&h).is_empty());
}

#[test]
fn dragging_an_arrow_moves_an_object_and_undo_brings_it_back() {
    let folder = Folder::new("move");
    let mut h = new(&folder, boxes());
    h.click(Role::TreeItem, "Post 2");
    let from = spot(&h, DVec3::ZERO);
    let toward = spot(&h, DVec3::X) - from;
    let grip = from + toward.normalized() * 70.0;
    h.drag(grip, grip + toward.normalized() * 60.0);
    let moved = place(&h, 2);
    assert!(moved.x > 0.1, "{moved:?}");
    assert!(moved.y.abs() < 1e-6 && moved.z.abs() < 1e-6, "{moved:?}");
    h.key_with(ctrl(), Key::Z);
    assert_eq!(place(&h, 2), DVec3::ZERO);

    // Escape gives up a drag that is under way.
    h.drag_hold(grip, grip + toward.normalized() * 60.0);
    assert!(place(&h, 2).x > 0.1);
    h.key(Key::Escape);
    assert_eq!(place(&h, 2), DVec3::ZERO);
    h.release();
    h.settle();
    assert_eq!(place(&h, 2), DVec3::ZERO);
}

#[test]
fn typed_numbers_go_to_all_selected_objects_in_one_step() {
    let folder = Folder::new("numbers");
    let mut h = new(&folder, boxes());
    h.key_with(ctrl(), Key::A);
    fill(&mut h, Role::SpinButton, "Position Y", "2.5");
    for (id, x) in [(1, -4.0), (2, 0.0), (3, 4.0)] {
        assert_eq!(place(&h, id), DVec3::new(x, 2.5, 0.0));
    }
    h.key_with(ctrl(), Key::Z);
    assert_eq!(place(&h, 3), DVec3::new(4.0, 0.0, 0.0));
    assert_eq!(h.state.screen.session().editor.undo_label(), None);

    // A drag on a number is one step too, however many frames it takes.
    let field = h.find(Role::SpinButton, "Position X").rect.center();
    h.drag(field, field + vec2(80.0, 0.0));
    let moved = place(&h, 1).x;
    assert!(moved > -4.0, "{moved}");
    assert!(
        (place(&h, 3).x - moved - 8.0).abs() < 1e-3,
        "the same for all"
    );
    h.key_with(ctrl(), Key::Z);
    assert_eq!(place(&h, 1).x, -4.0);
    assert_eq!(h.state.screen.session().editor.undo_label(), None);
}

/// The click that ends the typing chooses something else, in the list or in the
/// view. What was typed belongs to the object it was typed for.
#[test]
fn what_was_typed_goes_to_the_object_it_was_typed_for() {
    let folder = Folder::new("typed-for");
    let mut h = new(&folder, boxes());
    let start = |h: &mut Screen, role, name: &str, value: &str| {
        let at = h.find(role, name).rect.center();
        h.double_click_at(at);
        h.key_with(ctrl(), Key::A);
        h.type_text(value);
    };
    h.click(Role::TreeItem, "Post 1");
    start(&mut h, Role::TextInput, "Name", "Gate");
    h.click(Role::TreeItem, "Post 2");
    assert_eq!(chosen(&h), [2]);
    let names: Vec<_> = level(&h).entities.values().map(|e| &*e.name).collect();
    assert_eq!(names, ["Gate", "Post 2", "Post 3"]);

    start(&mut h, Role::SpinButton, "Position Y", "2.5");
    h.click(Role::TreeItem, "Post 3");
    assert_eq!(chosen(&h), [3]);
    assert_eq!([1, 2, 3].map(|id| place(&h, id).y), [0.0, 2.5, 0.0]);

    // Beside everything in the view, which chooses nothing.
    start(&mut h, Role::SpinButton, "Position Y", "1.5");
    let at = pos2(view(&h).left() + 5.0, view(&h).top() + 5.0);
    h.slow_click_at(at);
    assert!(chosen(&h).is_empty());
    assert_eq!([1, 2, 3].map(|id| place(&h, id).y), [0.0, 2.5, 1.5]);
}

#[test]
fn a_typed_turn_stays_as_it_was_typed() {
    let folder = Folder::new("turn");
    let mut h = new(&folder, boxes());
    h.click(Role::TreeItem, "Post 1");
    fill(&mut h, Role::SpinButton, "Turn Y", "135");
    fill(&mut h, Role::SpinButton, "Turn X", "10");
    let shown = |h: &Screen, name: &str| h.find(Role::SpinButton, name).number.unwrap();
    assert!((shown(&h, "Turn Y") - 135.0).abs() < 0.01, "{}", text(&h));
    assert!((shown(&h, "Turn X") - 10.0).abs() < 0.01, "{}", text(&h));
}

#[test]
fn objects_and_parts_are_made_from_menus() {
    let folder = Folder::new("create");
    let mut h = new(&folder, LevelDocument::new("Empty"));
    pick_menu(&mut h, "Create", "Spot Light");
    let id = chosen(&h)[0];
    let editor = &h.state.screen.session().editor;
    assert!(matches!(
        editor.light(id).unwrap().kind,
        LightKind::Spot { .. }
    ));
    assert!(h.try_find(Role::SpinButton, "Strength").is_some());

    // A physics shape on top, then as a ball.
    h.click(Role::Button, "Add part");
    h.click(Role::MenuItem, "Physics Shape");
    h.click(Role::ComboBox, "Shape");
    h.click(Role::ListBoxOption, "Ball");
    let editor = &h.state.screen.session().editor;
    let shape = &editor.collider(id).unwrap().shape;
    assert!(
        matches!(shape, Shape::Sphere { radius } if *radius == 0.5),
        "{shape:?}"
    );
    h.click(Role::CheckBox, "Hidden at Start");
    let parts = h.state.screen.session().editor.components(id);
    assert!(parts.unwrap().hidden);
    h.click(Role::Button, "Remove Light");
    assert_eq!(h.state.screen.session().editor.light(id), None);
    h.key_with(ctrl(), Key::Z);
    assert!(h.state.screen.session().editor.light(id).is_some());
}

#[test]
fn a_level_gets_another_moon() {
    let folder = Folder::new("moon");
    let mut empty = LevelDocument::new("Night");
    empty.world.sky.air = Some(Air::default());
    // It has just set.
    empty.world.sun = Some(Sun {
        direction: [1.0, 0.02, 0.0],
        ..Sun::default()
    });
    let mut h = new(&folder, empty);
    let moon = |h: &Screen| level(h).world.sky.air.unwrap().moon;
    // The first half one, wide as in a picture book.
    fill(&mut h, Role::SpinButton, "Day of the Moon", "7.383");
    fill(&mut h, Role::SpinButton, "Size of the Moon", "4");
    let now = moon(&h);
    assert_eq!((now.day, now.size, now.from), (7.383, 4.0, None));
    // A place of its own begins where that one stood, in the south.
    h.click(Role::CheckBox, "Own Place of the Moon");
    let height = h.find(Role::SpinButton, "Height of the Moon");
    assert!((height.number.unwrap() - 45.0).abs() < 0.5, "{height:?}");
    fill(&mut h, Role::SpinButton, "Height of the Moon", "10");
    let [x, y, z] = moon(&h).from.unwrap();
    assert!((y - 0.1736).abs() < 1e-3 && z > 0.98 && x.abs() < 0.03);
    h.key_with(ctrl(), Key::Z);
    h.key_with(ctrl(), Key::Z);
    assert_eq!(moon(&h), now);
    fill(&mut h, Role::SpinButton, "Clouds of Ice", "0.5");
    assert_eq!(level(&h).world.sky.air.unwrap().ice, 0.5);
    // Without its light there is nothing else to say about it.
    fill(&mut h, Role::SpinButton, "Moonlight", "0");
    assert_eq!(moon(&h).light, 0.0);
    assert!(
        h.try_find(Role::SpinButton, "Day of the Moon").is_none(),
        "it is still there"
    );
}

#[test]
fn a_walker_becomes_a_capsule_of_the_same_height() {
    let folder = Folder::new("walker");
    let mut h = new(&folder, LevelDocument::new("Empty"));
    pick_menu(&mut h, "Create", "Blocking Box");
    let id = chosen(&h)[0];
    fill(&mut h, Role::TextInput, "Name", "Guard");
    assert_eq!(level(&h).entities[&id].name, "Guard");
    h.click(Role::ComboBox, "Moves");
    h.click(Role::ListBoxOption, "Walks");
    let editor = &h.state.screen.session().editor;
    let collider = editor.collider(id).unwrap();
    assert_eq!(
        collider.shape,
        Shape::Capsule {
            radius: 1.0,
            height: 2.0
        }
    );
    assert!(h.find(Role::SpinButton, "Mass").number.unwrap() > 0.0);
}

#[test]
fn a_file_dragged_into_the_view_stands_on_the_surface() {
    let folder = Folder::new("drop");
    let mut h = new(&folder, LevelDocument::new("Empty"));
    fill(&mut h, Role::TextInput, "Find a file", "key.glb");
    let file = tile(&mut h, "key.glb");
    let to = spot(&h, DVec3::new(1.0, 0.0, 1.0));
    h.drag(file, to);
    let id = chosen(&h)[0];
    let at = place(&h, id);
    assert!((at - DVec3::new(1.0, 0.0, 1.0)).length() < 1e-3, "{at:?}");
    assert_eq!(level(&h).entities[&id].name, "key");
    assert_eq!(level(&h).assets.len(), 1);
    until(&mut h, "the model", |h| {
        h.state.screen.session().loading() == 0
    });

    // A double click places a file too.
    let row = tile(&mut h, "key.glb");
    h.double_click_at(row);
    assert_eq!(level(&h).entities.len(), 2);
}

#[test]
fn a_model_is_chosen_from_the_files_of_the_project() {
    let folder = Folder::new("slot");
    let mut h = new(&folder, boxes());
    h.click(Role::TreeItem, "Post 1");
    let file = h.find(Role::TreeItem, "models");
    h.double_click_at(file.rect.center());
    let file = tile(&mut h, "door.glb");
    let slot = (h.nodes().iter())
        .find(|node| node.name == "Model" && node.role != Role::Label)
        .unwrap_or_else(|| panic!("no slot\n{}", text(&h)))
        .rect
        .center();
    h.drag(file, slot);
    let editor = &h.state.screen.session().editor;
    let asset = &editor.model(1).expect("a model").asset;
    assert_eq!(level(&h).assets[asset].path, "models/door.glb");
    // The entry in the table and its use are one step.
    h.key_with(ctrl(), Key::Z);
    assert_eq!(level(&h).assets.len(), 0);
    assert_eq!(h.state.screen.session().editor.model(1), None);
}

#[test]
fn an_animation_graph_is_a_file_of_the_project_too() {
    let folder = Folder::new("graph");
    let graph = r#"{"format":"animation-graph","version":1,
        "clips":[{"name":"watch","file":"guard.glb","clip":"idle"}]}"#;
    std::fs::write(folder.0.join("models/moves.bsanim"), graph).unwrap();
    let mut h = new(&folder, boxes());
    h.click(Role::TreeItem, "Post 1");
    let file = h.find(Role::TreeItem, "models");
    h.double_click_at(file.rect.center());
    let give = |h: &mut Screen, file: &str, slot: &str| {
        let file = tile(h, file);
        let slot = (h.nodes().iter())
            .find(|node| node.name == slot && node.role != Role::Label)
            .unwrap_or_else(|| panic!("no slot {slot}\n{}", text(h)))
            .rect
            .center();
        h.drag(file, slot);
    };
    let animation = |h: &Screen| {
        let model = h.state.screen.session().editor.model(1);
        model.and_then(|model| model.animation.clone())
    };
    give(&mut h, "player.glb", "Model");
    assert_eq!(animation(&h), None);
    give(&mut h, "moves.bsanim", "Animation graph");
    let Some(Animation::Graph(graph)) = animation(&h) else {
        panic!("{:?}", animation(&h));
    };
    assert_eq!(level(&h).assets[&graph].path, "models/moves.bsanim");
    // The file it takes a clip from comes along.
    let has = |h: &Screen, path: &str| level(h).assets.values().any(|asset| asset.path == path);
    assert!(has(&h, "models/guard.glb"));
    // It stays when another figure takes over.
    give(&mut h, "guard.glb", "Model file");
    assert_eq!(animation(&h), Some(Animation::Graph(graph)));
    h.key_with(ctrl(), Key::Z);
    h.key_with(ctrl(), Key::Z);
    assert_eq!(animation(&h), None);
}

#[test]
fn a_sound_bank_and_reverb_zone_can_be_edited_in_the_inspector() {
    let folder = Folder::new("sound-bank-ui");
    std::fs::write(
        folder.0.join("sounds/main.bsbank"),
        r#"{ "format": "sound-bank", "version": 1, "events": {
            "torch": { "sound": "alarm.wav" }, "wind": { "sound": "alarm.wav" }
        } }"#,
    )
    .unwrap();
    let mut h = new(&folder, boxes());
    h.click(Role::TreeItem, "Post 1");
    let sounds = folder_row(&mut h, "sounds");
    h.double_click_at(sounds);
    let file = tile(&mut h, "main.bsbank");
    let slot = (h.nodes().iter())
        .find(|node| node.name == "Sound bank" && node.role != Role::Label)
        .unwrap_or_else(|| panic!("no Sound bank slot\n{}", text(&h)))
        .rect
        .center();
    h.drag(file, slot);
    let sound = h.state.screen.session().editor.sound(1).expect("sound");
    assert_eq!(level(&h).assets[&sound.asset].path, "sounds/main.bsbank");
    assert_eq!(sound.event.as_deref(), Some("torch"));

    h.click(Role::ComboBox, "Event");
    h.click(Role::ListBoxOption, "wind");
    assert_eq!(
        h.state
            .screen
            .session()
            .editor
            .sound(1)
            .unwrap()
            .event
            .as_deref(),
        Some("wind")
    );

    h.click(Role::Button, "Add part");
    h.click(Role::MenuItem, "Reverb Zone");
    let reverb = h.state.screen.session().editor.reverb(1).expect("reverb");
    assert_eq!(reverb.decay, 2.0);
    fill(&mut h, Role::SpinButton, "Decay", "3.5");
    assert_eq!(
        h.state.screen.session().editor.reverb(1).unwrap().decay,
        3.5
    );
    h.click(Role::Button, "Remove Reverb Zone");
    assert_eq!(h.state.screen.session().editor.reverb(1), None);

    // A place where pictures are finished in a way of their own starts with that of the level.
    h.click(Role::Button, "Add part");
    h.click(Role::MenuItem, "Finish of Pictures");
    let zone = |h: &Screen| {
        *h.state
            .screen
            .session()
            .editor
            .finish_zone(1)
            .expect("zone")
    };
    assert_eq!(zone(&h).finish, level(&h).world.finish);
    fill(&mut h, Role::SpinButton, "Warmth", "0.5");
    fill(&mut h, Role::SpinButton, "Priority", "3");
    let now = zone(&h);
    assert_eq!((now.finish.warmth, now.priority), (0.5, 3));
    h.click(Role::Button, "Remove Finish of Pictures");
    assert_eq!(h.state.screen.session().editor.finish_zone(1), None);
}

#[test]
fn an_effect_is_placed_with_its_picture_and_tuned() {
    let folder = Folder::new("effect");
    std::fs::create_dir_all(folder.0.join("effects")).unwrap();
    let fire = r#"{"format":"particle-effect","version":1,
        "emitters":[{"name":"flame","look":{"picture":"flame.png"}}]}"#;
    std::fs::write(folder.0.join("effects/fire.bsfx"), fire).unwrap();
    std::fs::write(folder.0.join("effects/flame.png"), "a picture").unwrap();
    let mut h = new(&folder, boxes());
    let row = h.find(Role::TreeItem, "effects");
    h.double_click_at(row.rect.center());
    let row = tile(&mut h, "fire.bsfx");
    let to = view(&h).center();
    h.drag(row, to);
    let id = *h.state.screen.session().editor.selection().first().unwrap();
    let effect = |h: &Screen| h.state.screen.session().editor.effect(id).cloned();
    let now = effect(&h).expect("an effect");
    assert_eq!(level(&h).assets[&now.asset].path, "effects/fire.bsfx");
    let paths: Vec<_> = level(&h).assets.values().map(|a| a.path.clone()).collect();
    assert!(paths.contains(&"effects/flame.png".to_owned()), "{paths:?}");
    assert_eq!(now, Effect::new(now.asset.clone()));
    for row in ["Amount", "Size", "Speed", "Tint", "Opacity"] {
        let there = h.nodes().iter().any(|node| node.name.contains(row));
        assert!(there, "no {row}\n{}", text(&h));
    }
    let row = tile(&mut h, "fire.bsfx");
    h.double_click_at(row);
    assert!(h.state.screen.editor_of("effects/fire.bsfx").is_some());
}

#[test]
fn a_cutscene_is_placed_with_its_files_and_gets_its_cast() {
    let folder = Folder::new("cutscene");
    std::fs::create_dir_all(folder.0.join("scenes")).unwrap();
    let scene = |name: &str, roles: &str, rest: &str| {
        let text =
            format!(r#"{{"format":"sequence","version":1,"length":4,"roles":[{roles}]{rest}}}"#);
        std::fs::write(folder.0.join(format!("scenes/{name}.bsseq")), text).unwrap();
    };
    let guard = r#"{"name":"Guard","position":[0,[[0,0],[2,1]],0]}"#;
    let shot = r#","shots":[{"at":0,"length":2,"sequence":"gate.bsseq"}]"#;
    scene("intro", guard, shot);
    scene(
        "gate",
        r#"{"name":"Gate"},{"name":"Bird","spawn":"bird"}"#,
        "",
    );
    let mut h = new(&folder, boxes());
    let row = h.find(Role::TreeItem, "scenes");
    h.double_click_at(row.rect.center());
    let row = tile(&mut h, "intro.bsseq");
    let to = view(&h).center();
    h.drag(row, to);
    let id = *h.state.screen.session().editor.selection().first().unwrap();
    let now = |h: &Screen| {
        let editor = &h.state.screen.session().editor;
        editor.sequence(id).cloned().expect("a cutscene")
    };
    assert_eq!(level(&h).assets[&now(&h).asset].path, "scenes/intro.bsseq");
    let mut paths = level(&h).assets.values().map(|asset| asset.path.clone());
    assert!(paths.any(|path| path == "scenes/gate.bsseq"));

    h.click(Role::CheckBox, "Starts by itself");
    fill(&mut h, Role::TextInput, "Guard", "Post 2");
    fill(&mut h, Role::TextInput, "Gate", "Nothing of this name");
    let shown = text(&h);
    assert!(shown.contains("no object is called"), "{shown}");
    assert!(shown.contains("New bird"), "{shown}");

    let scene = now(&h);
    assert!(scene.start);
    assert_eq!(scene.roles, [("Guard".to_owned(), 2)].into());
    fill(&mut h, Role::TextInput, "Guard", "Nobody");
    assert!(now(&h).roles.is_empty());
}

#[test]
fn letters_fly_the_camera_only_while_it_looks_around() {
    let folder = Folder::new("fly");
    let mut h = new(&folder, boxes());
    let mode = |h: &Screen| h.state.screen.viewport().gizmo.mode;
    let eye = |h: &Screen| h.state.screen.viewport().camera.eye();
    h.key(Key::E);
    assert_eq!(mode(&h), Mode::Rotate);
    let before = eye(&h);

    h.move_to(view(&h).center());
    h.button(PointerButton::Secondary, true);
    h.event(studio_ui::egui::Event::Key {
        key: Key::W,
        physical_key: Some(Key::W),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    });
    for _ in 0..30 {
        h.frame();
    }
    let forward = h.state.screen.viewport().camera.forward();
    let gone = eye(&h) - before;
    assert!(gone.dot(forward) > 1.0, "{gone:?}");
    assert!(gone.cross(forward).length() < 1e-6, "{gone:?}");
    h.button(PointerButton::Secondary, false);
    assert_eq!(mode(&h), Mode::Rotate, "W flew and did not pick a tool");

    // In a list, letters look for a name.
    h.click(Role::TreeItem, "Post 1");
    h.key(Key::R);
    assert_eq!(mode(&h), Mode::Rotate);
}

#[test]
fn the_brush_shapes_the_ground_where_the_mouse_is() {
    let folder = Folder::new("ground");
    let mut h = new(&folder, LevelDocument::new("Empty"));
    pick_menu(&mut h, "Create", "Ground");
    let flat = level(&h).terrain.clone();
    assert!(matches!(
        &flat,
        Some(Terrain {
            heightfield: None,
            ..
        })
    ));
    pick_menu(&mut h, "View", "Show Selection");
    h.key(Key::B);
    assert!(h.state.screen.viewport().sculpt.is_some());

    let at = view(&h).center();
    h.move_to(at);
    h.press();
    for _ in 0..30 {
        h.frame();
    }
    let changed = h.state.out.ground;
    assert!(changed.is_some(), "the picture has to know what changed");
    h.release();
    h.settle();
    let ground = h.state.screen.session().editor.ground_at([[0.0, 0.0]]);
    assert!(ground[0].y > 0.5, "{ground:?}");
    h.key_with(ctrl(), Key::Z);
    assert_eq!(level(&h).terrain, flat);
    h.key(Key::W);
    assert!(h.state.screen.viewport().sculpt.is_none());
}

#[test]
fn what_the_mouse_did_is_in_the_recorded_script_which_does_it_again() {
    let folder = Folder::new("recorded");
    let mut h = new(&folder, boxes());
    h.click(Role::MenuItem, "Tools");
    h.click(Role::MenuItemCheckBox, "Record Script");
    assert!(text(&h).contains("writes down a script"));
    // A drag of an arrow, a brush stroke and a road, each of many frames.
    h.click(Role::TreeItem, "Post 2");
    let from = spot(&h, DVec3::ZERO);
    let toward = (spot(&h, DVec3::X) - from).normalized();
    h.drag(from + toward * 70.0, from + toward * 130.0);
    let moved = place(&h, 2);
    assert!(moved.x > 0.1, "{moved:?}");
    pick_menu(&mut h, "Create", "Ground");
    pick_menu(&mut h, "View", "Show Selection");
    h.key(Key::B);
    h.move_to(view(&h).center());
    h.press();
    for _ in 0..30 {
        h.frame();
    }
    h.release();
    h.settle();
    h.key(Key::W);
    pick_menu(&mut h, "Create", "Road");
    let middle = view(&h).center();
    for by in [vec2(-120.0, 0.0), vec2(0.0, 60.0), vec2(120.0, 0.0)] {
        h.click_at(middle + by);
    }
    h.key(Key::Escape);
    let wanted = level(&h).clone();

    let run = |h: &mut Screen, name: &str, inputs: Loose| {
        let done = h.state.screen.run_command(name, &inputs, Step::default());
        done.unwrap_or_else(|why| panic!("{name}: {why}"))
    };
    let recorded = run(&mut h, "script.record", [("on", false.into())].into());
    let script = recorded
        .get("text")
        .and_then(Loose::text)
        .unwrap()
        .to_owned();
    let calls = |name: &str| script.matches(name).count();
    assert_eq!(calls("object.place("), 1, "{script}");
    assert_eq!(calls("ground.shape("), 1, "{script}");
    assert_eq!(calls("path.create("), 1, "{script}");

    let folder = Folder::new("recorded-again");
    let mut again = new(&folder, boxes());
    run(
        &mut again,
        "script.run",
        [("text", script.as_str().into())].into(),
    );
    assert!(*level(&again) == wanted, "{script}");
}

#[test]
fn a_road_is_drawn_from_the_menu_and_changed_in_its_form() {
    let folder = Folder::new("paths");
    let mut h = new(&folder, LevelDocument::new("Empty"));
    pick_menu(&mut h, "Create", "Ground");
    pick_menu(&mut h, "View", "Show Selection");
    pick_menu(&mut h, "Create", "Road");
    assert!(text(&h).contains("Escape to end"));
    let middle = view(&h).center();
    for by in [vec2(-120.0, 0.0), vec2(0.0, 60.0), vec2(120.0, 0.0)] {
        h.click_at(middle + by);
    }
    h.key(Key::Escape);
    assert!(h.state.screen.viewport().drawing.is_none());
    let &[id] = &chosen(&h)[..] else {
        panic!("the road is selected: {:?}", chosen(&h));
    };
    let points = |h: &Screen| {
        let path = h.state.screen.session().editor.path(id);
        path.map_or(0, |path| path.points.len())
    };
    assert_eq!(points(&h), 3);
    assert!(text(&h).contains("Click one in the view"));

    // The one in the middle, taken in the view.
    let editor = &h.state.screen.session().editor;
    let at = editor.path_points(id)[1];
    let at = spot(&h, at);
    h.click_at(at);
    assert!(text(&h).contains("2 of 3"), "{}", text(&h));
    h.click(Role::CheckBox, "Own width");
    fill(&mut h, Role::SpinButton, "Width here", "7");
    let path = h.state.screen.session().editor.path(id).unwrap();
    let widths: Vec<_> = path.points.iter().map(|point| point.width).collect();
    assert_eq!(widths, [None, Some(7.0), None]);
    h.key(Key::Delete);
    assert_eq!(points(&h), 2);
    assert_eq!(chosen(&h), [id]);
    // Nothing is held any more, so the whole path goes.
    let at = view(&h).center();
    h.move_to(at);
    h.key(Key::Delete);
    assert!(chosen(&h).is_empty());
    assert!(level(&h).entities.is_empty());
    h.key_with(ctrl(), Key::Z);
    h.key_with(ctrl(), Key::Z);
    assert_eq!(points(&h), 3);
}

#[test]
fn unsaved_changes_are_asked_about() {
    let folder = Folder::new("unsaved");
    let mut h = open(&folder);
    let before = fs::read(folder.level()).unwrap();
    pick_menu(&mut h, "Create", "Camera");
    h.state.screen.leave(Request::Close);
    h.settle();
    h.click(Role::Button, "Cancel");
    assert_eq!(h.state.requests, []);
    assert_eq!(fs::read(folder.level()).unwrap(), before);

    h.key_with(ctrl(), Key::W);
    // The tool bar has a button with this name too, so by the keyboard.
    h.key(Key::Enter);
    assert_eq!(h.state.requests, [Request::Close]);
    let saved = LevelDocument::load_from_path(&folder.level()).unwrap();
    assert_eq!(saved, *level(&h));
}

#[test]
fn changes_by_another_program_are_noticed_and_never_lost_silently() {
    let folder = Folder::new("outside");
    let mut h = open(&folder);
    let write = |name: &str| {
        let mut other = LevelDocument::load_from_path(&folder.level()).unwrap();
        other.name = name.to_owned();
        other.save_to_path(&folder.level()).unwrap();
    };
    write("Longer name from outside");
    h.frame_after(2.0);
    h.settle();
    h.click(Role::Button, "Read Again");
    assert_eq!(level(&h).name, "Longer name from outside");

    pick_menu(&mut h, "Create", "Camera");
    write("An even longer name from outside");
    h.frame_after(2.0);
    h.settle();
    h.click(Role::Button, "Keep Mine");
    h.key_with(ctrl(), Key::S);
    let disk = || LevelDocument::load_from_path(&folder.level()).unwrap();
    assert_eq!(disk().name, "An even longer name from outside");
    h.click(Role::Button, "Replace");
    until(&mut h, "the disk", is_saved);
    assert_eq!(disk(), *level(&h));
}

fn is_saved(h: &Screen) -> bool {
    !h.state.screen.session().editor.is_dirty()
}

#[test]
fn the_window_goes_on_while_the_level_is_saved() {
    let folder = Folder::new("saving");
    let mut h = open(&folder);
    let disk = || LevelDocument::load_from_path(&folder.level()).unwrap();
    // Twice at once: what was done in between is there as well.
    pick_menu(&mut h, "Create", "Camera");
    h.key_with(ctrl(), Key::S);
    pick_menu(&mut h, "Create", "Camera");
    h.key_with(ctrl(), Key::S);
    until(&mut h, "the disk", is_saved);
    assert_eq!(disk(), *level(&h));
    assert!(text(&h).contains("Saved"), "{}", text(&h));
    assert!(!text(&h).contains("changed by another program"));

    // It cannot be written beside its place.
    let mut staged = folder.level().into_os_string();
    staged.push(format!(".{}.tmp", std::process::id()));
    fs::create_dir(&staged).unwrap();
    let before = disk();
    pick_menu(&mut h, "Create", "Camera");
    h.key_with(ctrl(), Key::S);
    until(&mut h, "the problem", |h| text(h).contains("gate.bslevel:"));
    assert!(!is_saved(&h));
    // Closing asks, for nothing is saved, and goes on only when it is. The tool bar has a button
    // with the name of the answer, so by the keyboard.
    h.state.screen.leave(Request::Close);
    h.settle();
    h.key(Key::Enter);
    h.settle();
    assert!(h.state.requests.is_empty(), "{:?}", h.state.requests);
    assert_eq!(disk(), before);
    fs::remove_dir(&staged).unwrap();
    h.state.screen.leave(Request::Close);
    h.settle();
    h.key(Key::Enter);
    h.settle();
    assert_eq!(h.state.requests.len(), 1);
    assert_eq!(disk(), *level(&h));
}

#[test]
fn a_group_keeps_everything_in_place() {
    let folder = Folder::new("group");
    let mut h = new(&folder, boxes());
    h.key_with(ctrl(), Key::A);
    h.key_with(ctrl(), Key::G);
    let group = chosen(&h)[0];
    let editor = &h.state.screen.session().editor;
    for (id, x) in [(1, -4.0), (2, 0.0), (3, 4.0)] {
        assert_eq!(editor.parent(id), Some(group));
        assert_eq!(place(&h, id), DVec3::new(x, 0.0, 0.0));
    }
    assert_eq!(place(&h, group), DVec3::ZERO);
    h.key_with(ctrl(), Key::Z);
    assert_eq!(level(&h).entities.len(), 3);
}

#[test]
fn a_prefab_copy_is_changed_alone() {
    let folder = Folder::new("prefab");
    let mut h = new(&folder, LevelDocument::new("Empty"));
    pick_menu(&mut h, "Create", "Point Light");
    h.click(Role::MenuItem, "Edit");
    h.click(Role::MenuItem, "Prefab");
    h.click(Role::MenuItem, "Make Prefab…");
    h.click(Role::Button, "Make Prefab");
    assert_eq!(level(&h).prefabs.len(), 1);
    let first = chosen(&h)[0];
    h.key_with(ctrl(), Key::D);
    let second = chosen(&h)[0];
    assert_ne!(first, second);
    fill(&mut h, Role::SpinButton, "Strength", "9");
    let editor = &h.state.screen.session().editor;
    assert_eq!(editor.light(second).unwrap().intensity, 9.0);
    assert_eq!(editor.light(first).unwrap().intensity, 5.0);
}

#[test]
fn a_narrow_window_still_works() {
    let folder = Folder::new("narrow");
    let mut h = new(&folder, boxes());
    h.resize([420.0, 300.0]);
    h.key_with(ctrl(), Key::A);
    h.resize([1.0, 1.0]);
    h.resize([1440.0, 860.0]);
    let at = pos2(view(&h).left() + 5.0, view(&h).top() + 5.0);
    h.slow_click_at(at);
    assert!(chosen(&h).is_empty());
}

fn item(h: &Screen, name: &str) -> Pos2 {
    let at = h.find(Role::TreeItem, name).rect;
    pos2(at.left() + 60.0, at.center().y)
}

#[test]
fn an_animation_graph_is_made_changed_and_saved_beside_the_level() {
    let folder = Folder::new("graph-panel");
    let mut h = open(&folder);
    let guard = (h.state.screen.session().editor.objects())
        .find(|&id| {
            let parts = h.state.screen.session().editor.components(id).unwrap();
            parts
                .model
                .as_ref()
                .is_some_and(|m| m.asset == "guard_model")
        })
        .unwrap();
    h.state.screen.session_mut().editor.select([guard]);
    h.settle();
    // It is below what fits into the panel.
    let name = h.find(Role::TextInput, "Name").rect.center();
    h.move_to(name);
    h.wheel(vec2(0.0, -30.0));
    h.settle();
    h.click(Role::Button, "Make Graph…");
    h.click(Role::Button, "Make Graph");
    let path = folder.0.join("models/guard.bsanim");
    assert!(path.exists(), "{}", text(&h));
    let animation = |h: &Screen| {
        let editor = &h.state.screen.session().editor;
        let parts = editor.components(guard).unwrap().into_owned();
        parts.model.unwrap().animation
    };
    assert_eq!(animation(&h), Some(Animation::Graph("guard_2".into())));
    until(&mut h, "the figure", |h| {
        let trial = h.state.screen.graph().unwrap().trial();
        trial.model().is_some() && !trial.waiting()
    });
    let trial = h.state.screen.graph().unwrap().trial();
    assert_eq!(
        (trial.figure(), &trial.problem),
        (Some("models/guard.glb"), &None)
    );
    h.key_with(ctrl(), Key::S);
    h.settle();

    // Steps belong to the panel that someone works in.
    h.click(Role::Button, "State idle");
    h.key_with(ctrl(), Key::D);
    let states = |h: &Screen| {
        let graph = h.state.screen.graph().unwrap().graph();
        graph.machines[0].states.len()
    };
    assert_eq!(states(&h), 2);
    let objects = level(&h).entities.len();
    h.key_with(ctrl(), Key::Z);
    assert_eq!((states(&h), level(&h).entities.len()), (1, objects));
    assert!(animation(&h).is_some(), "the level's steps stay");
    h.click(Role::Button, "State idle");
    h.key_with(ctrl(), Key::D);
    h.key_with(ctrl(), Key::S);
    h.settle();
    let saved = fs::read_to_string(&path).unwrap();
    assert!(saved.contains("idle 2"));

    // A closed panel does not lose changes.
    h.click(Role::Button, "State idle");
    h.key(Key::Delete);
    assert_eq!(states(&h), 1);
    h.click(Role::Button, "Close guard.bsanim");
    assert!(
        text(&h).contains("Save the changes to guard.bsanim?"),
        "{}",
        text(&h)
    );
    h.click(Role::Button, "Don't Save");
    assert!(h.state.screen.graph().is_none());

    // The file opens it again as it was saved.
    let folder = item(&h, "models");
    h.double_click_at(folder);
    let at = tile(&mut h, "guard.bsanim");
    h.double_click_at(at);
    h.settle();
    assert_eq!(states(&h), 2);
}

/// Selects a file in the panel and does something with a key.
fn with_file(h: &mut Screen, folder: &str, name: &str, key: Key) {
    let at = folder_row(h, folder);
    h.slow_click_at(at);
    let at = tile(h, name);
    h.slow_click_at(at);
    h.key(key);
}

fn asks(h: &mut Screen, title: &str) {
    until(h, title, |h| text(h).contains(title));
}

#[test]
fn moving_a_file_changes_the_open_level_with_it() {
    let folder = Folder::new("rename");
    let mut h = open(&folder);
    let has = |h: &Screen, path: &str| level(h).assets.values().any(|asset| asset.path == path);
    assert!(has(&h, "models/key.glb"));
    with_file(&mut h, "models", "key.glb", Key::F2);
    h.type_text("silver");
    h.key(Key::Enter);
    asks(&mut h, "Rename key.glb to silver.glb?");
    h.click(Role::Button, "Rename");
    until(&mut h, "the level", |h| has(h, "models/silver.glb"));
    assert!(!has(&h, "models/key.glb") && !h.state.screen.session().editor.is_dirty());
    assert!(!text(&h).contains("changed by another program"));
    until(&mut h, "the model", |h| {
        h.state.screen.session().loading() == 0
    });
    assert_eq!(h.state.screen.session().problems().len(), 0);

    // The one in the message, not the one for the level at the top.
    let undo = h.find_all(Role::Button, "Undo");
    let undo = undo.iter().map(|node| node.rect.center());
    let undo = undo.max_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
    h.click_at(undo);
    until(&mut h, "the old name", |h| has(h, "models/key.glb"));
    assert!(folder.0.join("models/key.glb").exists());
}

#[test]
fn an_unsaved_level_keeps_its_files_where_they_are() {
    let folder = Folder::new("unsaved-files");
    let mut h = open(&folder);
    let id = h.state.screen.session().editor.objects().next().unwrap();
    let editor = &mut h.state.screen.session_mut().editor;
    editor.select([id]);
    editor.duplicate_selected().unwrap();
    h.settle();
    with_file(&mut h, "models", "key.glb", Key::F2);
    h.type_text("silver");
    h.key(Key::Enter);
    asks(&mut h, "gate.bslevel has unsaved changes");
    assert!(!h.find(Role::Button, "Rename").enabled);
    h.key(Key::Escape);
    assert!(folder.0.join("models/key.glb").exists());
}

#[test]
fn keys_in_the_files_do_not_change_the_level() {
    let folder = Folder::new("keys");
    let mut h = new(&folder, boxes());
    h.click(Role::TreeItem, "Post 1");
    h.key_with(ctrl(), Key::D);
    assert_eq!(level(&h).entities.len(), 4);
    with_file(&mut h, "models", "wall.glb", Key::Delete);
    asks(&mut h, "Delete wall.glb?");
    h.click(Role::Button, "Delete");
    until(&mut h, "it to go", |h| {
        h.try_find(Role::ListBoxOption, "wall.glb").is_none()
    });
    assert!(!folder.0.join("models/wall.glb").exists());
    assert_eq!(level(&h).entities.len(), 4);
    let at = tile(&mut h, "door.glb");
    h.slow_click_at(at);
    h.key_with(ctrl(), Key::Z);
    until(&mut h, "it to come back", |_| {
        folder.0.join("models/wall.glb").exists()
    });
    assert_eq!(
        level(&h).entities.len(),
        4,
        "undo in the files is for files"
    );
}

#[test]
fn the_open_level_moves_with_its_file() {
    let folder = Folder::new("move-level");
    let mut h = open(&folder);
    with_file(&mut h, "levels", "gate.bslevel", Key::F2);
    h.type_text("yard");
    h.key(Key::Enter);
    let there = folder.0.join("levels/yard.bslevel");
    // Something may refer to it, and then the screen asks first.
    until(&mut h, "an answer", |h| {
        there.exists() || text(h).contains("Rename gate.bslevel to yard.bslevel?")
    });
    if !there.exists() {
        h.click(Role::Button, "Rename");
    }
    until(&mut h, "the new place", |h| {
        h.state.screen.session().path() == there
    });
    assert_eq!(h.state.requests, [], "it stays open");
    let editor = &h.state.screen.session().editor;
    assert!(!editor.is_dirty() && !text(&h).contains("changed by another program"));
}

#[test]
fn steps_of_the_level_can_be_undone_after_its_files_were_moved() {
    let folder = Folder::new("steps");
    let mut h = open(&folder);
    let before = level(&h).clone();
    let paths = |h: &Screen| -> Vec<String> {
        let assets = level(h).assets.values();
        assets.map(|asset| asset.path.clone()).collect()
    };
    // Two steps, and one of them is taken back: it can be done again later.
    let session = h.state.screen.session_mut();
    let place = |path: &str, session: &mut game_editor::session::Session| {
        session.place(path, foundation::vec::DVec3::ZERO).unwrap()
    };
    std::fs::copy(
        folder.0.join("models/key.glb"),
        folder.0.join("models/other.glb"),
    )
    .unwrap();
    let key = place("models/key.glb", session);
    let other = place("models/other.glb", session);
    session.editor.undo();
    session.save(false).unwrap();
    h.settle();

    // Another model than the one of the step that was taken back, and then that one.
    for (old, new) in [("key.glb", "silver"), ("other.glb", "gold")] {
        with_file(&mut h, "models", old, Key::F2);
        h.type_text(new);
        h.key(Key::Enter);
        let there = folder.0.join(format!("models/{new}.glb"));
        until(&mut h, "an answer", |h| {
            there.exists() || text(h).contains(&format!("Rename {old} to {new}.glb?"))
        });
        if !there.exists() {
            h.click(Role::Button, "Rename");
        }
        until(&mut h, "the message", |h| {
            text(h).contains(&format!("Renamed {old} to {new}.glb"))
        });
    }
    let has = |h: &Screen, path: &str| paths(h).iter().any(|it| it == path);
    assert!(has(&h, "models/silver.glb") && !has(&h, "models/key.glb"));
    assert!(!h.state.screen.session().editor.is_dirty());

    let editor = &mut h.state.screen.session_mut().editor;
    editor.redo();
    assert!(editor.level().entities.contains_key(&other));
    assert!(
        has(&h, "models/gold.glb") && !has(&h, "models/other.glb"),
        "{:?}",
        paths(&h)
    );
    until(&mut h, "the models", |h| {
        h.state.screen.session().loading() == 0
    });
    assert_eq!(h.state.screen.session().problems().len(), 0);

    let editor = &mut h.state.screen.session_mut().editor;
    editor.undo();
    editor.undo();
    assert!(!editor.level().entities.contains_key(&key));
    // As at the beginning, except for the name of the file.
    let mut now = editor.level().clone();
    for asset in now.assets.values_mut() {
        if asset.path == "models/silver.glb" {
            asset.path = "models/key.glb".to_owned();
        }
    }
    assert_eq!(now, before);
    // It can be saved and read again.
    let session = h.state.screen.session_mut();
    session.save(false).unwrap();
    let path = session.path().to_owned();
    let read = game_editor::session::Session::open(&path).unwrap();
    assert_eq!(read.editor.level(), session.editor.level());
}

#[test]
fn an_open_sound_bank_follows_its_sounds() {
    let folder = Folder::new("bank-moves");
    let bank = r#"{ "format": "sound-bank", "version": 1, "events": {
        "ring": { "sound": "alarm.wav" }, "take": { "sound": "sounds/pickup.wav" }
    } }"#;
    std::fs::write(folder.0.join("sounds/main.bsbank"), bank).unwrap();
    let mut h = open(&folder);
    with_file(&mut h, "sounds", "main.bsbank", Key::Enter);
    let sounds = |h: &mut Screen| {
        let Some(Editor::Bank(bank)) = h.state.screen.editor_of("sounds/main.bsbank") else {
            return Vec::new();
        };
        bank.bank().sounds().into_iter().collect()
    };
    assert_eq!(sounds(&mut h), ["alarm.wav", "sounds/pickup.wav"]);

    let rename = |h: &mut Screen, old: &str, new: &str| {
        let at = tile(h, old);
        h.slow_click_at(at);
        h.key(Key::F2);
        h.type_text(new);
        h.key(Key::Enter);
        asks(h, &format!("Rename {old} to {new}.wav?"));
    };
    rename(&mut h, "alarm.wav", "bell");
    h.click(Role::Button, "Rename");
    until(&mut h, "the new name", |h| {
        text(h).contains("Renamed alarm.wav to bell.wav")
    });
    assert_eq!(sounds(&mut h), ["bell.wav", "sounds/pickup.wav"]);

    // With changes that are not saved, what it names has to stay.
    h.click(Role::Button, "Add Event");
    h.click(Role::ListBoxOption, "sounds/bell.wav");
    let editor = h.state.screen.editor_of("sounds/main.bsbank").unwrap();
    assert!(editor.is_dirty());
    rename(&mut h, "pickup.wav", "take");
    assert!(
        text(&h).contains("main.bsbank has unsaved changes"),
        "{}",
        text(&h)
    );
    assert!(!h.find(Role::Button, "Rename").enabled);
    h.key(Key::Escape);
    assert!(folder.0.join("sounds/pickup.wav").exists());
}

#[test]
fn a_sound_bank_is_made_filled_and_used_by_an_object() {
    let folder = Folder::new("bank-panel");
    let mut h = open(&folder);
    let files = level(&h).assets.len();
    pick_menu(&mut h, "Create", "Sound Bank…");
    assert!(text(&h).contains("sounds/sounds.bsbank"), "{}", text(&h));
    h.click(Role::Button, "Make Bank");
    let path = folder.0.join("sounds/sounds.bsbank");
    assert!(path.exists(), "{}", text(&h));
    until(&mut h, "the new file", |h| {
        !text(h).contains("looking for files")
    });

    // An object cannot play from a bank without anything in it.
    let picked = |h: &mut Screen| {
        let id = (h.state.screen.session().editor.objects())
            .find(|&id| h.state.screen.session().editor.name(id) == Some("Key"))
            .expect("there is a key");
        h.state.screen.session_mut().editor.select([id]);
        h.settle();
        id
    };
    let key = picked(&mut h);
    // The key has more parts than fit in the window.
    fill(&mut h, Role::TextInput, "Filter properties", "sound");
    let choose = |h: &mut Screen| {
        h.click(Role::ComboBox, "Sound bank");
        h.type_text("bsbank");
        h.key(Key::Enter);
    };
    choose(&mut h);
    assert!(text(&h).contains("has no events yet"), "{}", text(&h));

    // Two events, made and saved in the panel of the bank.
    let bank = |h: &mut Screen| {
        let Some(Editor::Bank(bank)) = h.state.screen.editor_of("sounds/sounds.bsbank") else {
            panic!("the bank is open");
        };
        let names = bank.bank().events.events.keys().cloned();
        (names.collect::<Vec<_>>(), bank.is_dirty())
    };
    h.click(Role::Tab, "sounds.bsbank");
    let objects = level(&h).entities.len();
    for file in ["sounds/pickup.wav", "sounds/alarm.wav"] {
        h.click(Role::Button, "Add Event");
        h.click(Role::ListBoxOption, file);
    }
    let made = vec!["alarm".to_owned(), "pickup".to_owned()];
    assert_eq!(bank(&mut h), (made.clone(), true), "{}", text(&h));
    h.key_with(ctrl(), Key::Z);
    assert_eq!(bank(&mut h).0, ["pickup"], "steps of the bank only");
    h.key_with(Modifiers::CTRL | Modifiers::SHIFT, Key::Z);
    h.key_with(ctrl(), Key::S);
    h.settle();
    assert_eq!(bank(&mut h), (made, false));
    assert_eq!(level(&h).entities.len(), objects);
    choose(&mut h);
    let sound = |h: &Screen| {
        let editor = &h.state.screen.session().editor;
        editor.components(key).unwrap().into_owned().sound.unwrap()
    };
    assert_eq!(sound(&h).event.as_deref(), Some("alarm"), "{}", text(&h));
    assert_eq!(level(&h).assets.len(), files + 1, "its sounds were there");
    h.click(Role::ComboBox, "Event");
    h.click(Role::ListBoxOption, "pickup");
    assert_eq!(sound(&h).event.as_deref(), Some("pickup"));

    // The closed panel opens again from the object that uses the bank.
    h.click(Role::Button, "Close sounds.bsbank");
    assert!(h.state.screen.editor_of("sounds/sounds.bsbank").is_none());
    h.click(Role::Button, "Edit Bank");
    assert_eq!(bank(&mut h).0.len(), 2);
}

#[test]
fn a_particle_effect_is_made_and_given_to_an_object() {
    // Beside those that the materials have.
    const EFFECT: &str = "materials/effects/effect.bsfx";
    let folder = Folder::new("effect-panel");
    let mut h = open(&folder);
    pick_menu(&mut h, "Create", "Particle Effect…");
    h.click(Role::Button, "Make Effect");
    let path = folder.0.join(EFFECT);
    assert!(path.exists(), "{}", text(&h));
    until(&mut h, "the new file", |h| {
        !text(h).contains("looking for files")
    });
    let key = (h.state.screen.session().editor.objects())
        .find(|&id| h.state.screen.session().editor.name(id) == Some("Key"))
        .expect("there is a key");
    h.state.screen.session_mut().editor.select([key]);
    h.settle();
    fill(&mut h, Role::TextInput, "Filter properties", "effect");
    h.click(Role::ComboBox, "Effect");
    h.type_text("effect.bsfx");
    h.key(Key::Enter);
    let editor = &h.state.screen.session().editor;
    let effect = editor.components(key).unwrap().into_owned().effect;
    let effect = effect.unwrap_or_else(|| panic!("no effect\n{}", text(&h)));
    assert_eq!(level(&h).assets[&effect.asset].path, EFFECT);

    // A change is saved, and the level knows what is in the file now.
    let hash = level(&h).assets[&effect.asset].sha256.clone();
    h.state.screen.session_mut().save(false).unwrap();
    h.settle();
    h.click(Role::Button, "Close effect.bsfx");
    assert!(h.state.screen.editor_of(EFFECT).is_none());
    h.click(Role::Button, "Edit Effect");
    let rate = |h: &mut Screen| {
        let Some(Editor::Effect(screen)) = h.state.screen.editor_of(EFFECT) else {
            panic!("the effect is open");
        };
        (screen.effect().emitters[0].rate, screen.is_dirty())
    };
    fill(&mut h, Role::SpinButton, "Per second", "33");
    assert_eq!(rate(&mut h), (33.0, true));
    h.key_with(ctrl(), Key::S);
    h.settle();
    assert_eq!(rate(&mut h), (33.0, false));
    until(&mut h, "the level to know the file", |h| {
        level(h).assets[&effect.asset].sha256 != hash
    });
    let game = game_runtime::world::Project::open(&folder.level());
    assert!(game.is_ok(), "{:?}", game.err());
}

#[test]
fn effects_go_on_in_the_level_and_hit_what_is_there() {
    let folder = Folder::new("effect-level");
    let drops = r#"{"format":"particle-effect","version":1,"emitters":[{"name":"drops",
        "rate":100,"life":3,"speed":0,"gravity":1,"size":0.1,"hits":{"bounce":0,"radius":0}}]}"#;
    std::fs::write(folder.0.join("drops.bsfx"), drops).unwrap();
    // A table, one metre high.
    let mut level = LevelDocument::new("Table");
    let shape = Shape::Box([4.0, 1.0, 4.0]);
    let table = Components {
        collider: Some(Collider::new(shape, Body::Static)),
        ..Components::default()
    };
    level
        .entities
        .insert(1, Entity::new("Table", table).at([0.0, 0.5, 0.0]));
    let mut h = new(&folder, level);
    let session = h.state.screen.session_mut();
    let at = DVec3::new(0.0, 3.0, 0.0);
    let id = session.place("drops.bsfx", at).unwrap();
    until(&mut h, "drops", |h| h.state.screen.burning().count() > 150);
    // How low the lowest one is.
    let lowest = |h: &Screen| {
        let mut heights = Vec::new();
        for shown in h.state.screen.burning().shown() {
            for batch in shown.running.batches() {
                batch.draw(1.0, &mut heights, |drawn| drawn.position.y);
            }
        }
        heights.into_iter().fold(f32::INFINITY, f32::min)
    };
    assert!((0.9..1.1).contains(&lowest(&h)), "{}", lowest(&h));

    // Without the table they fall on.
    let editor = &mut h.state.screen.session_mut().editor;
    editor.select([1]);
    editor.delete_selected().unwrap();
    until(&mut h, "deep drops", |h| lowest(h) < -5.0);

    // What its panel says counts before it is saved.
    h.state.screen.open_file("drops.bsfx");
    h.settle();
    let Some(Editor::Effect(panel)) = h.state.screen.editor_of("drops.bsfx") else {
        panic!("the effect is open");
    };
    assert_eq!(panel.effect().emitters[0].rate, 100.0);
    fill(&mut h, Role::SpinButton, "Per second", "0");
    h.click(Role::Tab, "Table");
    until(&mut h, "the last drop", |h| {
        h.state.screen.burning().count() == 0
    });
    let editor = &mut h.state.screen.session_mut().editor;
    editor.select([id]);
    editor.delete_selected().unwrap();
    h.settle();
    assert!(h.state.screen.burning().shown().is_empty());
}

/// The mouse over a panel makes frames of the interface, but no more pictures of the level.
#[test]
fn effects_are_drawn_as_seldom_as_at_rest_until_the_view_moves() {
    let folder = Folder::new("effect-pace");
    let sparks = r#"{"format":"particle-effect","version":1,"emitters":[{"name":"sparks",
        "rate":100,"life":1,"speed":1,"size":0.1}]}"#;
    std::fs::write(folder.0.join("sparks.bsfx"), sparks).unwrap();
    let mut h = new(&folder, LevelDocument::new("Sparks"));
    let session = h.state.screen.session_mut();
    session.place("sparks.bsfx", DVec3::ZERO).unwrap();
    until(&mut h, "sparks", |h| h.state.screen.burning().count() > 50);
    let mut time = 1000.0;
    // Two seconds, and in how many of their 240 frames the level looked different.
    let mut pictures = |h: &mut Screen, turn: f64| {
        let mut last = h.state.screen.burning().changes();
        let mut count = 0;
        for _ in 0..240 {
            time += 1.0 / 120.0;
            h.state.screen.viewport_mut().camera.orbit([turn, 0.0]);
            h.frame_with(RawInput {
                time: Some(time),
                ..RawInput::default()
            });
            let now = h.state.screen.burning().changes();
            count += usize::from(now != last);
            last = now;
        }
        count
    };
    pictures(&mut h, 0.0);
    let there = h.state.screen.burning().count();
    let still = pictures(&mut h, 0.0);
    assert!((55..=61).contains(&still), "{still}");
    // They are as fast as before: as many begin as end.
    let now = h.state.screen.burning().count();
    assert!(now.abs_diff(there) < 10, "{there} and {now}");
    let moving = pictures(&mut h, 1.0);
    assert!(moving > 230, "{moving}");
}

/// Nothing is drawn for a person who works in another window.
#[test]
fn effects_stand_still_while_no_window_of_studio_is_used() {
    let folder = Folder::new("effect-rest");
    let sparks = r#"{"format":"particle-effect","version":1,"emitters":[{"name":"sparks",
        "rate":100,"life":1,"speed":1,"size":0.1}]}"#;
    std::fs::write(folder.0.join("sparks.bsfx"), sparks).unwrap();
    let mut h = new(&folder, LevelDocument::new("Sparks"));
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    h.ctx.set_request_repaint_callback(move |_| {
        count.fetch_add(1, Ordering::Relaxed);
    });
    // Frames without the focus, and whether what burns changed in them and asked for more.
    let mut time = 1000.0;
    let mut away = |h: &mut Screen, other: bool| {
        let before = h.state.screen.burning().changes();
        for frame in 0..60 {
            if frame == 30 {
                asked.store(0, Ordering::Relaxed);
            }
            time += 0.1;
            let mut raw = RawInput {
                time: Some(time),
                focused: false,
                ..RawInput::default()
            };
            let window = ViewportInfo {
                focused: Some(other),
                ..ViewportInfo::default()
            };
            raw.viewports
                .insert(ViewportId::from_hash_of("other"), window);
            h.frame_with(raw);
        }
        let moved = h.state.screen.burning().changes() != before;
        (moved, asked.load(Ordering::Relaxed) > 0)
    };
    // It begins without anybody there, and the picture shows it.
    let session = h.state.screen.session_mut();
    session.place("sparks.bsfx", DVec3::ZERO).unwrap();
    let end = Instant::now() + Duration::from_secs(60);
    while h.state.screen.burning().count() == 0 {
        assert!(Instant::now() < end, "there are never sparks");
        std::thread::sleep(Duration::from_millis(5));
        away(&mut h, false);
    }
    let there = h.state.screen.burning().count();
    assert!(there > 50, "{there}");
    assert_eq!(away(&mut h, false), (false, false));
    assert_eq!(h.state.screen.burning().count(), there);
    // Another window of Studio is as good as this one.
    assert_eq!(away(&mut h, true), (true, true));
    assert!(!away(&mut h, false).1);
    let before = h.state.screen.burning().changes();
    until(&mut h, "more sparks", |h| {
        h.state.screen.burning().changes() > before + 10
    });
}

/// Large ground is read around the effect, and particles lie on it as they do in a game.
#[test]
fn particles_hit_large_ground_in_the_editor() {
    let folder = Folder::new("effect-land");
    let drops = r#"{"format":"particle-effect","version":1,"emitters":[{"name":"drops",
        "rate":100,"life":3,"speed":0,"gravity":1,"size":0.1,"hits":{"bounce":0,"radius":0}}]}"#;
    std::fs::write(folder.0.join("drops.bsfx"), drops).unwrap();
    let mut h = new(&folder, LevelDocument::new("Wide"));
    let session = h.state.screen.session_mut();
    session.create_land(8).unwrap();
    session
        .place("drops.bsfx", DVec3::new(20.0, 3.0, -30.0))
        .unwrap();
    let heights = |h: &Screen| {
        let mut heights = Vec::new();
        for shown in h.state.screen.burning().shown() {
            for batch in shown.running.batches() {
                batch.draw(1.0, &mut heights, |drawn| drawn.position.y);
            }
        }
        heights
    };
    // Those that fell before the ground was read are gone after three seconds.
    until(&mut h, "drops that lie on the ground", |h| {
        let all = heights(h);
        let lying = all.iter().filter(|y| y.abs() < 0.05).count();
        lying > 100 && all.iter().all(|y| *y > -0.05)
    });
}

#[test]
fn a_decal_is_made_given_to_an_object_and_shows_unsaved() {
    let folder = Folder::new("decal-panel");
    let mut h = open(&folder);
    pick_menu(&mut h, "Create", "Decal…");
    h.click(Role::Button, "Make Decal");
    assert!(folder.0.join("decal.bsdecal").exists(), "{}", text(&h));
    until(&mut h, "the new file", |h| {
        !text(h).contains("looking for files")
    });
    let key = (h.state.screen.session().editor.objects())
        .find(|&id| h.state.screen.session().editor.name(id) == Some("Key"))
        .expect("there is a key");
    h.state.screen.session_mut().editor.select([key]);
    h.settle();
    fill(&mut h, Role::TextInput, "Filter properties", "decal");
    h.click(Role::ComboBox, "Decal");
    h.type_text("bsdecal");
    h.key(Key::Enter);
    let editor = &h.state.screen.session().editor;
    let decal = editor.components(key).unwrap().into_owned().decal;
    let decal = decal.unwrap_or_else(|| panic!("no decal\n{}", text(&h)));
    assert_eq!(level(&h).assets[&decal.asset].path, "decal.bsdecal");
    let sizes = |h: &Screen| -> Vec<f32> {
        let shown = h.state.screen.hanging().shown();
        shown.iter().map(|decal| decal.place.scale.x).collect()
    };
    // Its panel lies over the view, which draws nothing while nobody sees it.
    h.click(Role::Tab, "The gate");
    until(&mut h, "the decal", |h| sizes(h).len() == 1);
    let before = sizes(&h)[0];

    // What its panel says counts before it is saved.
    let hash = level(&h).assets[&decal.asset].sha256.clone();
    h.state.screen.session_mut().save(false).unwrap();
    h.settle();
    h.click(Role::Button, "Close decal.bsdecal");
    assert!(h.state.screen.editor_of("decal.bsdecal").is_none());
    h.click(Role::Button, "Edit Decal");
    let dirty = |h: &mut Screen| {
        let Some(Editor::Decal(screen)) = h.state.screen.editor_of("decal.bsdecal") else {
            panic!("the decal is open");
        };
        screen.is_dirty()
    };
    // Tall enough for all of what the panel has.
    h.resize([1440.0, 1300.0]);
    h.settle();
    fill(&mut h, Role::SpinButton, "Width", "3");
    assert!(dirty(&mut h));
    h.click(Role::Tab, "The gate");
    until(&mut h, "the wider decal", |h| sizes(h)[0] > before * 1.5);
    let wide = sizes(&h)[0];
    h.click(Role::Tab, "decal.bsdecal");
    h.key_with(ctrl(), Key::S);
    h.settle();
    assert!(!dirty(&mut h));
    until(&mut h, "the level to know the file", |h| {
        level(h).assets[&decal.asset].sha256 != hash
    });
    h.click(Role::Button, "Close decal.bsdecal");
    until(&mut h, "the saved decal", |h| sizes(h) == [wide]);
    let game = game_runtime::world::Project::open(&folder.level());
    assert!(game.is_ok(), "{:?}", game.err());
}

#[test]
fn a_menu_is_made_and_put_into_the_level_for_scripts() {
    let folder = Folder::new("menu-panel");
    let mut h = open(&folder);
    pick_menu(&mut h, "Create", "Menu or Display…");
    h.click(Role::Button, "Make Screen");
    let path = folder.0.join("menu.bsui");
    assert!(path.exists(), "{}", text(&h));
    until(&mut h, "the new file", |h| {
        !text(h).contains("looking for files")
    });
    h.state.screen.session_mut().editor.select([]);
    h.settle();
    fill(
        &mut h,
        Role::TextInput,
        "Filter properties",
        "files for scripts",
    );
    let files = level(&h).assets.len();
    h.click(Role::ComboBox, "Add");
    h.type_text("bsui");
    h.key(Key::Enter);
    assert_eq!(level(&h).assets["menu"].path, "menu.bsui", "{}", text(&h));
    fill(&mut h, Role::TextInput, "menu.bsui", "start");
    assert_eq!(level(&h).assets["start"].path, "menu.bsui");
    assert_eq!(level(&h).assets.len(), files + 1);

    // Its own steps, and saving it tells the level.
    let hash = level(&h).assets["start"].sha256.clone();
    h.state.screen.open_file("menu.bsui");
    h.settle();
    h.click(Role::Button, "Add Part");
    h.click(Role::Button, "Text");
    let Some(Editor::Menu(menu)) = h.state.screen.editor_of("menu.bsui") else {
        panic!("the menu is open");
    };
    assert_eq!(menu.screen().root.children.len(), 1);
    assert!(menu.is_dirty());
    h.key_with(ctrl(), Key::S);
    h.settle();
    h.state.screen.session_mut().save(false).unwrap();
    assert_ne!(level(&h).assets["start"].sha256, hash);

    h.click(Role::Button, "Remove menu.bsui");
    assert_eq!(level(&h).assets.len(), files);
}

#[test]
fn the_controls_and_the_network_have_panels() {
    let folder = Folder::new("settings");
    let mut h = open(&folder);
    h.click(Role::MenuItem, "View");
    h.click(Role::MenuItem, "Controls of the Game");
    // One that the game has already, one with its usual controls, and a new one.
    fill(&mut h, Role::TextInput, "language", "k, pad:back");
    fill(&mut h, Role::TextInput, "jump", "j");
    fill(&mut h, Role::TextInput, "New Action", "whistle");
    fill(&mut h, Role::TextInput, "whistle", "no_such_key");
    fill(&mut h, Role::TextInput, "whistle", "q");
    h.click(Role::Button, "Remove move_x");
    h.key_with(ctrl(), Key::S);
    h.settle();
    let text = fs::read_to_string(folder.0.join("levels/input.toml")).unwrap();
    for line in [
        "language = [\"k\", \"pad:back\"]\n",
        "jump = [\"j\"]\n",
        "whistle = [\"q\"]\n",
    ] {
        assert!(text.contains(line), "{line}{text}");
    }
    assert!(!text.contains("move_x"), "{text}");

    h.click(Role::MenuItem, "View");
    h.click(Role::MenuItem, "Network of the Game");
    fill(&mut h, Role::SpinButton, "Most Players", "8");
    h.key_with(ctrl(), Key::S);
    h.settle();
    let text = fs::read_to_string(folder.0.join("levels/network.toml")).unwrap();
    assert!(text.contains("max_players = 8\n"), "{text}");
}

/// Turns the surfaces on or off, as from the menu.
fn navigation(h: &mut Screen) {
    h.click(Role::MenuItem, "View");
    h.click(Role::MenuItemCheckBox, "Navigation");
}

/// Shows the properties that match, or all for nothing.
fn filter(h: &mut Screen, words: &str) {
    let at = h.find(Role::TextInput, "Filter properties").rect.center();
    h.double_click_at(at);
    h.key_with(ctrl(), Key::A);
    h.key(Key::Backspace);
    h.type_text(words);
    h.settle();
}

/// Lets frames pass until the surfaces that show are as new as the level.
fn surfaces(h: &mut Screen) {
    h.frame();
    until(h, "the surfaces", |h| {
        matches!(h.state.screen.navigation(), Some((_, false)))
    });
}

/// Whether there is floor to walk on over a place, as the view shows it.
fn floor(h: &Screen, x: f32, z: f32) -> bool {
    let (shown, _) = h.state.screen.navigation().expect("surfaces show");
    shown.drawing.triangles.iter().any(|&([a, b, c], _)| {
        let side = |p: Vec3, q: Vec3| (q.x - p.x) * (z - p.z) - (q.z - p.z) * (x - p.x);
        let sides = [side(a, b), side(b, c), side(c, a)];
        let inside = sides.iter().all(|&s| s >= 0.0) || sides.iter().all(|&s| s <= 0.0);
        inside && a.y < 0.5
    })
}

fn yard() -> LevelDocument {
    let mut level = LevelDocument::new("Yard");
    level.terrain = Some(Terrain::flat(20.0));
    let guard = Entity::new("Guard", Default::default());
    level.entities.insert(1, guard.at([-3.0, 0.9, 0.0]));
    let mut wall = Entity::new("Wall", Default::default()).at([3.0, 1.5, 0.0]);
    let Content::Own(parts) = &mut wall.content else {
        unreachable!()
    };
    std::sync::Arc::make_mut(parts).collider =
        Some(Collider::new(Shape::Box([2.0, 3.0, 2.0]), Body::Static));
    level.entities.insert(2, wall);
    level
}

#[test]
fn a_walker_is_made_and_set_and_its_surface_follows_the_walls() {
    let folder = Folder::new("navigation");
    let mut h = new(&folder, yard());
    h.click(Role::TreeItem, "Guard");
    h.click(Role::Button, "Add part");
    h.click(Role::MenuItem, "Walker");
    let editor = &h.state.screen.session().editor;
    assert_eq!(editor.walker(1).unwrap().speed, 3.5);
    assert_eq!(level(&h).world.navigation.len(), 1);
    assert_eq!(h.unnamed_controls().len(), 0, "{:?}", h.unnamed_controls());

    fill(&mut h, Role::SpinButton, "Speed", "5");
    assert_eq!(
        h.state.screen.session().editor.walker(1).unwrap().speed,
        5.0
    );
    h.key_with(ctrl(), Key::Z);
    assert_eq!(
        h.state.screen.session().editor.walker(1).unwrap().speed,
        3.5
    );
    // Adding it was one step, the level's navigation with it.
    h.key_with(ctrl(), Key::Z);
    assert_eq!(h.state.screen.session().editor.walker(1), None);
    assert!(level(&h).world.navigation.is_empty());
    h.key_with(ctrl() | Modifiers::SHIFT, Key::Z);
    assert!(h.state.screen.session().editor.walker(1).is_some());

    assert!(h.state.screen.navigation().is_none());
    navigation(&mut h);
    surfaces(&mut h);
    assert!(floor(&h, 0.0, 0.0));
    assert!(!floor(&h, 3.0, 0.0), "no floor inside the wall");

    h.click(Role::TreeItem, "Wall");
    fill(&mut h, Role::SpinButton, "Position X", "-6");
    surfaces(&mut h);
    assert!(floor(&h, 3.0, 0.0) && !floor(&h, -6.0, 0.0));
    h.key_with(ctrl(), Key::Z);
    surfaces(&mut h);
    assert!(!floor(&h, 3.0, 0.0) && floor(&h, -6.0, 0.0));
    navigation(&mut h);
    assert!(h.state.screen.navigation().is_none());
}

#[test]
fn links_volumes_and_area_types_are_made_and_set() {
    let folder = Folder::new("links");
    let mut h = new(&folder, yard());
    pick_menu(&mut h, "Create", "Nav Volume");
    let id = chosen(&h)[0];
    assert_eq!(level(&h).world.navigation.len(), 1);
    assert_eq!(h.unnamed_controls().len(), 0, "{:?}", h.unnamed_controls());

    // An area type of the level, then the volume is of it.
    h.state.screen.session_mut().editor.select([]);
    h.settle();
    // The settings of the level's navigation are below its sky and fog.
    filter(&mut h, "area");
    fill(&mut h, Role::TextInput, "New area type", "mud");
    assert_eq!(level(&h).world.nav_areas.get("mud"), Some(&1.0));
    fill(&mut h, Role::SpinButton, "Cost of mud", "4");
    assert_eq!(level(&h).world.nav_areas.get("mud"), Some(&4.0));
    assert_eq!(h.unnamed_controls().len(), 0, "{:?}", h.unnamed_controls());
    filter(&mut h, "radius");
    fill(&mut h, Role::SpinButton, "Radius", "0.3");
    assert_eq!(level(&h).world.navigation[0].radius, 0.3);
    filter(&mut h, "");
    h.click(Role::TreeItem, "Nav Volume");
    h.click(Role::ComboBox, "Ground inside");
    h.click(Role::ListBoxOption, "mud");
    let editor = &h.state.screen.session().editor;
    assert_eq!(editor.nav_volume(id).unwrap().area.as_deref(), Some("mud"));

    pick_menu(&mut h, "Create", "Nav Link");
    let link = chosen(&h)[0];
    fill(&mut h, Role::SpinButton, "Leads to X", "3");
    let editor = &h.state.screen.session().editor;
    assert_eq!(editor.nav_link(link).unwrap().end, [3.0, 0.0, 0.0]);
    h.click(Role::CheckBox, "One way");
    let editor = &h.state.screen.session().editor;
    assert!(editor.nav_link(link).unwrap().one_way);
    assert_eq!(h.unnamed_controls().len(), 0, "{:?}", h.unnamed_controls());
}

#[test]
fn a_model_is_made_to_break() {
    let folder = Folder::new("breaking");
    // Three rows of blocks. The walls of the example have tiles on top, which are parts as well.
    let mut corners = Vec::new();
    let mut triangles = Vec::new();
    for (row, blocks) in [(0, 10), (1, 11), (2, 10)] {
        for block in 0..blocks {
            let shift = 1.2 * (row % 2) as f32;
            let left = (2.4 * block as f32 - shift).max(0.0) - 12.0;
            let right = (2.4 * (block + 1) as f32 - shift).min(24.0) - 12.0;
            let first = (corners.len() / 3) as u16;
            for corner in 0..8_u8 {
                let pick =
                    |bit: u8, low: f32, high: f32| [low, high][usize::from(corner >> bit & 1)];
                let low = row as f32 - 1.5;
                corners.extend([
                    pick(0, left, right),
                    pick(1, low, low + 1.0),
                    pick(2, -0.25, 0.25),
                ]);
            }
            let faces = [
                [0, 2, 3, 1],
                [4, 5, 7, 6],
                [0, 1, 5, 4],
                [2, 6, 7, 3],
                [0, 4, 6, 2],
                [1, 3, 7, 5],
            ];
            for [a, b, c, d] in faces {
                triangles.extend([a, b, c, a, c, d].map(|corner: u16| first + corner));
            }
        }
    }
    let mut bytes: Vec<u8> = corners.iter().flat_map(|n: &f32| n.to_le_bytes()).collect();
    let split = bytes.len();
    bytes.extend(triangles.iter().flat_map(|n| n.to_le_bytes()));
    let (all, count) = (bytes.len(), corners.len() / 3);
    let model = format!(
        r#"{{ "asset": {{ "version": "2.0" }},
        "buffers": [{{ "uri": "blocks.bin", "byteLength": {all} }}],
        "bufferViews": [{{ "buffer": 0, "byteLength": {split} }},
            {{ "buffer": 0, "byteOffset": {split}, "byteLength": {} }}],
        "accessors": [{{ "bufferView": 0, "componentType": 5126, "count": {count}, "type": "VEC3",
            "min": [-12, -1.5, -0.25], "max": [12, 1.5, 0.25] }},
            {{ "bufferView": 1, "componentType": 5123, "count": {}, "type": "SCALAR" }}],
        "meshes": [{{ "primitives": [{{ "attributes": {{ "POSITION": 0 }}, "indices": 1 }}] }}],
        "nodes": [{{ "mesh": 0 }}], "scenes": [{{ "nodes": [0] }}], "scene": 0 }}"#,
        all - split,
        triangles.len()
    );
    fs::write(folder.0.join("blocks.bin"), bytes).unwrap();
    fs::write(folder.0.join("blocks.gltf"), model).unwrap();
    let mut h = new(&folder, LevelDocument::new("Empty"));
    fill(&mut h, Role::TextInput, "Find a file", "blocks.gltf");
    let file = tile(&mut h, "blocks.gltf");
    let to = spot(&h, DVec3::new(0.0, 0.0, 0.0));
    h.drag(file, to);
    let id = chosen(&h)[0];
    until(&mut h, "the model", |h| {
        h.state.screen.session().loading() == 0
    });
    let parts = |h: &Screen| match &level(h).entities[&id].content {
        Content::Own(parts) => (**parts).clone(),
        Content::Instance(_) => unreachable!(),
    };
    let breaks = |h: &Screen| parts(h).breakable.unwrap();

    // It gets a shape for physics with it, in one step.
    h.click(Role::Button, "Add part");
    h.click(Role::MenuItem, "Breaking");
    let collider = parts(&h).collider.unwrap();
    assert!(matches!(collider.shape, Shape::Box(_)), "{collider:?}");
    assert_eq!(collider.body, Body::Static);
    assert_eq!(breaks(&h).pattern, BreakPattern::Chunks(40));
    assert_eq!(breaks(&h).held, Held::Bottom);
    assert_eq!(h.unnamed_controls().len(), 0, "{:?}", h.unnamed_controls());
    h.key_with(ctrl(), Key::Z);
    assert!(parts(&h).breakable.is_none() && parts(&h).collider.is_none());
    h.key_with(ctrl() | Modifiers::SHIFT, Key::Z);

    // Its cuts show on its surface.
    let cuts = |h: &mut Screen| {
        until(h, "the cuts", |h| h.state.screen.cuts().is_some());
        h.state.screen.cuts().unwrap().clone()
    };
    let found = cuts(&mut h).unwrap();
    // Small or thin pieces break into fewer than the most.
    assert!((60..=160).contains(&found.pieces), "{}", found.pieces);
    assert!(found.lines.iter().any(|l| l.first) && found.lines.iter().any(|l| !l.first));
    for shown in [false, true] {
        h.click(Role::MenuItem, "View");
        h.click(Role::MenuItemCheckBox, "Break Lines");
        if !shown {
            assert!(h.state.screen.cuts().is_none());
        }
    }
    assert_eq!(cuts(&mut h).unwrap().pieces, found.pieces);

    h.click(Role::ComboBox, "Made of");
    h.click(Role::ListBoxOption, "Glass");
    assert_eq!(breaks(&h).pattern, BreakPattern::Shards(80));
    fill(&mut h, Role::SpinButton, "Pieces", "24");
    assert_eq!(breaks(&h).pattern, BreakPattern::Shards(24));
    let found = cuts(&mut h).unwrap();
    // Each part of the model has at least one.
    assert!((18..=36).contains(&found.pieces), "{}", found.pieces);
    h.click(Role::ComboBox, "Held at");
    h.click(Role::ListBoxOption, "All Edges");
    assert_eq!(breaks(&h).held, Held::Edges);

    // What falls is held by nothing, and what stands has to be held again.
    h.click(Role::ComboBox, "Moves");
    h.click(Role::ListBoxOption, "By Physics");
    assert_eq!(breaks(&h).held, Held::Loose);
    assert!(h.try_find(Role::ComboBox, "Held at").is_none());
    h.click(Role::ComboBox, "Moves");
    h.click(Role::ListBoxOption, "Never");
    assert_eq!(breaks(&h).held, Held::Bottom);

    h.click(Role::Button, "Remove Breaking");
    assert!(parts(&h).breakable.is_none() && parts(&h).collider.is_some());
}

#[test]
fn a_door_and_a_car_are_made_and_set() {
    let folder = Folder::new("moving");
    let mut h = new(&folder, yard());
    h.click(Role::TreeItem, "Guard");
    h.hold(ctrl());
    h.click(Role::TreeItem, "Wall");
    h.hold(Modifiers::NONE);
    h.click(Role::Button, "Add part");
    h.click(Role::MenuItem, "Joint");
    let joint = |h: &Screen| {
        let editor = &h.state.screen.session().editor;
        editor.joint(1).cloned().or(editor.joint(2).cloned())
    };
    // The wall stands, so both fall now or one hangs on the other.
    assert!(joint(&h).is_some());
    h.click(Role::TreeItem, "Guard");
    h.key_with(ctrl(), Key::Z);
    assert!(joint(&h).is_none());

    h.click(Role::TreeItem, "Guard");
    h.click(Role::Button, "Add part");
    h.click(Role::MenuItem, "Joint");
    filter(&mut h, "joint");
    h.click(Role::ComboBox, "Kind");
    h.click(Role::ListBoxOption, "Hinge");
    let guide = |h: &Screen| match joint(h).unwrap().kind {
        JointKind::Hinge(guide) => guide,
        other => panic!("{other:?}"),
    };
    assert_eq!(guide(&h), Guide::new([0.0, 1.0, 0.0]));
    assert_eq!(h.unnamed_controls().len(), 0, "{:?}", h.unnamed_controls());
    fill(&mut h, Role::TextInput, "Fastened to", "Wall");
    assert_eq!(joint(&h).unwrap().to, Some(2));
    fill(&mut h, Role::SpinButton, "Joint at X", "-0.5");
    assert_eq!(joint(&h).unwrap().at, [-0.5, 0.0, 0.0]);
    h.click(Role::CheckBox, "Has limits");
    fill(&mut h, Role::SpinButton, "From", "-110");
    fill(&mut h, Role::SpinButton, "To", "0");
    assert_eq!(guide(&h).limits, Some([-110.0, 0.0]));
    h.click(Role::ComboBox, "Moved by");
    h.click(Role::ListBoxOption, "Spring");
    fill(&mut h, Role::SpinButton, "Goes to", "-90");
    let drive = Drive::Spring {
        target: -90.0,
        hertz: 1.0,
        damping: 1.0,
        force: None,
    };
    assert_eq!(guide(&h).drive, Some(drive));
    h.click(Role::CheckBox, "Can break");
    fill(&mut h, Role::SpinButton, "Breaks at", "500");
    assert_eq!(joint(&h).unwrap().break_force, Some(500.0));
    fill(&mut h, Role::TextInput, "Fastened to", "World");
    assert_eq!(joint(&h).unwrap().to, None);
    filter(&mut h, "");
    h.click(Role::Button, "Remove Joint");
    assert!(joint(&h).is_none());

    // Four wheels come with a vehicle, and go with it.
    h.click(Role::TreeItem, "Wall");
    h.click(Role::Button, "Add part");
    h.click(Role::MenuItem, "Vehicle");
    let wheels = |h: &Screen| {
        let editor = &h.state.screen.session().editor;
        let all = editor.objects().filter(|&id| editor.wheel(id).is_some());
        all.count()
    };
    assert_eq!(wheels(&h), 4);
    filter(&mut h, "vehicle");
    fill(&mut h, Role::SpinButton, "Top speed", "55");
    let editor = &h.state.screen.session().editor;
    assert_eq!(editor.vehicle(2).unwrap().top, 55.0);
    assert_eq!(h.unnamed_controls().len(), 0, "{:?}", h.unnamed_controls());
    filter(&mut h, "");
    h.click(Role::Button, "Remove Vehicle");
    assert_eq!(wheels(&h), 0);

    let ragdoll = |h: &Screen| {
        let editor = &h.state.screen.session().editor;
        editor.components(2).unwrap().ragdoll
    };
    h.click(Role::Button, "Add part");
    h.click(Role::MenuItem, "Ragdoll");
    assert_eq!(ragdoll(&h), Some(Ragdoll::default()));
    filter(&mut h, "ragdoll");
    h.click(Role::CheckBox, "Lies there from the start");
    h.click(Role::CheckBox, "Has its own weight");
    fill(&mut h, Role::SpinButton, "Weight", "95");
    let heavy = Ragdoll {
        mass: Some(95.0),
        limp: true,
    };
    assert_eq!(ragdoll(&h), Some(heavy));
    filter(&mut h, "");
    h.click(Role::Button, "Remove Ragdoll");
    assert_eq!(ragdoll(&h), None);
}

#[test]
fn a_child_of_a_figure_is_hung_on_one_of_its_joints() {
    let folder = Folder::new("on-joint");
    let mut h = open(&folder);
    let mut sword = Entity::new("Sword", Default::default());
    sword.parent = Some(3);
    let sword = h.state.screen.session_mut().editor.add(sword).unwrap();
    until(&mut h, "the figure", |h| {
        let editor = &h.state.screen.session().editor;
        !editor.joints_above(sword).is_empty()
    });
    let joint = |h: &Screen| {
        let editor = &h.state.screen.session().editor;
        editor.parent_joint(sword).map(str::to_owned)
    };
    h.click(Role::ComboBox, "On joint");
    h.click(Role::ListBoxOption, "arm.r");
    assert_eq!(joint(&h).as_deref(), Some("arm.r"));
    h.click(Role::ComboBox, "On joint");
    h.click(Role::ListBoxOption, "None");
    assert_eq!(joint(&h), None);
    // One step each.
    h.key_with(ctrl(), Key::Z);
    assert_eq!(joint(&h).as_deref(), Some("arm.r"));
    h.key_with(ctrl(), Key::Z);
    assert_eq!(joint(&h), None);

    h.click(Role::TreeItem, "Floor");
    let shows = h.nodes().iter().any(|node| node.name == "On joint");
    assert!(!shows, "the floor hangs on nothing");
}

#[test]
fn a_mind_is_made_and_given_to_an_object_with_senses() {
    let folder = Folder::new("mind-panel");
    let mut h = open(&folder);
    // Tall enough for all of what the object has.
    h.resize([1440.0, 1500.0]);
    pick_menu(&mut h, "Create", "Mind…");
    h.click(Role::Button, "Make Mind");
    assert!(folder.0.join("mind.bsmind").exists(), "{}", text(&h));
    until(&mut h, "the new file", |h| {
        !text(h).contains("looking for files")
    });
    let key = (h.state.screen.session().editor.objects())
        .find(|&id| h.state.screen.session().editor.name(id) == Some("Key"))
        .expect("there is a key");
    h.state.screen.session_mut().editor.select([key]);
    h.settle();
    fill(&mut h, Role::TextInput, "Filter properties", "mind");
    h.click(Role::ComboBox, "Mind");
    h.type_text("bsmind");
    h.key(Key::Enter);
    let parts = |h: &Screen| {
        let editor = &h.state.screen.session().editor;
        editor.components(key).unwrap().into_owned()
    };
    let asset = parts(&h).mind;
    let asset = asset.unwrap_or_else(|| panic!("no mind\n{}", text(&h)));
    assert_eq!(level(&h).assets[&asset].path, "mind.bsmind");

    let at = h.find(Role::TextInput, "Filter properties").rect.center();
    h.click_at(at);
    h.key_with(ctrl(), Key::A);
    h.key(Key::Delete);
    h.click(Role::Button, "Add part");
    h.click(Role::MenuItem, "Senses");
    assert_eq!(parts(&h).senses, Some(Default::default()), "{}", text(&h));
    fill(&mut h, Role::TextInput, "Filter properties", "senses");
    fill(&mut h, Role::SpinButton, "Sees as far as", "35");
    fill(&mut h, Role::TextInput, "Looks out for", "player, friend");
    let senses = parts(&h).senses.unwrap();
    assert_eq!((senses.sight, senses.of.len()), (35.0, 2));
    // It has to look out for somebody.
    fill(&mut h, Role::TextInput, "Looks out for", " ");
    assert_eq!(parts(&h).senses.unwrap(), senses);

    h.state.screen.session_mut().save(false).unwrap();
    h.settle();
    h.click(Role::Button, "Close mind.bsmind");
    fill(&mut h, Role::TextInput, "Filter properties", "mind");
    h.click(Role::Button, "Edit Mind");
    assert!(matches!(
        h.state.screen.editor_of("mind.bsmind"),
        Some(Editor::Mind(_))
    ));
    let game = game_runtime::world::Project::open(&folder.level());
    assert!(game.is_ok(), "{:?}", game.err());
}

#[test]
fn plants_are_chosen_and_placed_in_the_ground_panel() {
    let folder = Folder::new("plants");
    let mut h = new(&folder, LevelDocument::new("Empty"));
    pick_menu(&mut h, "Create", "Ground");
    h.click(Role::MenuItem, "View");
    h.click(Role::MenuItem, "Panels");
    h.click(Role::MenuItem, "Ground");
    let plants = |h: &Screen| level(h).terrain.as_ref().unwrap().plants.clone();
    let press = |h: &mut Screen, name: &str| {
        until(h, name, |h| h.try_find(Role::Button, name).is_some());
        h.click(Role::Button, name);
    };
    press(&mut h, "Add Layer");
    let layer = level(&h).terrain.as_ref().unwrap().layers[0].name.clone();
    press(&mut h, "Add Plants");
    let grass = plants(&h)[0].clone();
    assert_eq!((grass.model.clone(), grass.on.clone()), (None, Some(layer)));
    // The pointer is on the panel, whose rows go on below.
    h.wheel(vec2(0.0, -6.0));
    fill(&mut h, Role::SpinButton, "One every", "0.5");
    assert_eq!(plants(&h)[0].every, 0.5);
    // The least and the most push each other along.
    fill(&mut h, Role::SpinButton, "Height least", "0.6");
    assert_eq!(plants(&h)[0].size, [0.6, 0.6]);

    // What grows on a layer stays there when it gets another name.
    h.wheel(vec2(0.0, 60.0));
    fill(&mut h, Role::TextInput, "Name", "Moss");
    assert_eq!(plants(&h)[0].on.as_deref(), Some("Moss"));
    h.key_with(ctrl(), Key::Z);
    h.key_with(ctrl(), Key::Z);
    assert_eq!(plants(&h)[0].size, grass.size, "each change is one step");
    assert_eq!(h.unnamed_controls().len(), 0, "{:?}", h.unnamed_controls());
}

#[test]
fn a_layer_gets_what_it_is_like_to_touch() {
    let folder = Folder::new("touch-panel");
    let drops = r#"{"format":"particle-effect","version":1,"emitters":[{"name":"drops"}]}"#;
    std::fs::write(folder.0.join("drops.bsfx"), drops).unwrap();
    let mut h = new(&folder, LevelDocument::new("Empty"));
    pick_menu(&mut h, "Create", "Ground");
    h.click(Role::MenuItem, "View");
    h.click(Role::MenuItem, "Panels");
    h.click(Role::MenuItem, "Ground");
    until(&mut h, "Add Layer", |h| {
        h.try_find(Role::Button, "Add Layer").is_some()
    });
    h.click(Role::Button, "Add Layer");
    let layer = |h: &Screen| level(h).terrain.as_ref().unwrap().layers[0].clone();
    fill(&mut h, Role::SpinButton, "Friction", "0.25");
    assert_eq!((layer(&h).friction, layer(&h).grip), (0.25, None));
    assert_eq!(layer(&h).tyre_grip(), 0.5, "tyres go by the friction");
    fill(&mut h, Role::SpinButton, "Tyre grip", "0.3");
    assert_eq!(layer(&h).grip, Some(0.3));
    fill(&mut h, Role::SpinButton, "Tyre grip", "0.5");
    assert_eq!(layer(&h).grip, None, "as the friction says");
    h.click(Role::ComboBox, "Dust");
    h.type_text("drops");
    h.key(Key::Enter);
    let dust = layer(&h).dust.unwrap_or_else(|| panic!("{}", text(&h)));
    assert_eq!(level(&h).assets[&dust].path, "drops.bsfx");
    h.key_with(ctrl(), Key::Z);
    assert_eq!(layer(&h).dust, None);
    assert_eq!(h.unnamed_controls().len(), 0, "{:?}", h.unnamed_controls());
}

#[test]
fn heights_are_read_and_written_beside_the_editor() {
    let folder = Folder::new("heights-panel");
    let mut h = new(&folder, LevelDocument::new("Empty"));
    let (from, to) = (folder.0.join("a.r16"), folder.0.join("b"));
    // Goes up along x, 100 steps for each point.
    let numbers = (0..33 * 33).flat_map(|i| ((i % 33) as u16 * 100).to_le_bytes());
    std::fs::write(&from, numbers.collect::<Vec<_>>()).unwrap();
    h.state.screen.heights_from(&from);
    until(&mut h, "the heights", |h| level(h).terrain.is_some());
    assert!(
        text(&h).contains("33 x 33 points from a.r16"),
        "{}",
        text(&h)
    );
    let ground = level(&h).terrain.clone().unwrap();
    let field = ground.heightfield.as_ref().unwrap();
    assert_eq!((ground.size, field.ncols), (32.0, 33));
    // Black is 256 m below zero, as in Unreal, and white as far above it.
    assert!((field.heights[32] - (-256.0 + 3200.0 / 128.0)).abs() < 0.001);

    h.click(Role::MenuItem, "View");
    h.click(Role::MenuItem, "Panels");
    h.click(Role::MenuItem, "Ground");
    until(&mut h, "Fit", |h| h.try_find(Role::Button, "Fit").is_some());
    h.click(Role::Button, "Fit");
    h.state.screen.heights_to(to);
    let png = folder.0.join("b.png");
    until(&mut h, "the picture", |_| png.exists());
    let picture = std::fs::File::open(&png).unwrap();
    let picture = mediaio::grey16::read_png(picture, 100).unwrap();
    assert_eq!((picture.values[0], picture.values[32]), (0, u16::MAX));

    std::fs::write(&from, b"odd").unwrap();
    h.state.screen.heights_from(&from);
    until(&mut h, "what is wrong", |h| text(h).contains("no square"));
    assert_eq!(level(&h).terrain.as_ref(), Some(&ground));
}

/// A model of one triangle twice, with two materials that have names.
const CHEST: &str = r#"{ "asset": { "version": "2.0" },
    "buffers": [{ "uri": "chest.bin", "byteLength": 36 }],
    "bufferViews": [{ "buffer": 0, "byteLength": 36 }],
    "accessors": [{ "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3",
        "min": [0, 0, 0], "max": [1, 1, 0] }],
    "materials": [{ "name": "wood" }, { "name": "iron" }],
    "meshes": [{ "primitives": [
        { "attributes": { "POSITION": 0 }, "material": 0 },
        { "attributes": { "POSITION": 0 }, "material": 1 }
    ] }],
    "nodes": [{ "mesh": 0 }], "scenes": [{ "nodes": [0] }], "scene": 0 }"#;

#[test]
fn a_material_is_made_and_put_on_a_model_or_one_of_its_parts() {
    const MATERIAL: &str = "materials/material.bsmat";
    let folder = Folder::new("material-panel");
    let corners = [0.0_f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    let bytes: Vec<u8> = corners.iter().flat_map(|n| n.to_le_bytes()).collect();
    fs::write(folder.0.join("chest.bin"), bytes).unwrap();
    fs::write(folder.0.join("chest.gltf"), CHEST).unwrap();
    let mut h = new(&folder, LevelDocument::new("Chest"));
    let session = h.state.screen.session_mut();
    let id = session.place("chest.gltf", DVec3::ZERO).unwrap();
    until(&mut h, "the model", |h| {
        h.state.screen.session().loading() == 0
    });
    pick_menu(&mut h, "Create", "Material…");
    h.click(Role::Button, "Make Material");
    assert!(folder.0.join(MATERIAL).exists(), "{}", text(&h));
    assert!(matches!(
        h.state.screen.editor_of(MATERIAL),
        Some(Editor::Material(_))
    ));
    until(&mut h, "the new file", |h| {
        !text(h).contains("looking for files")
    });
    h.state.screen.session_mut().editor.select([id]);
    h.settle();
    fill(&mut h, Role::TextInput, "Filter properties", "material");
    let worn = |h: &Screen| -> Vec<(String, String)> {
        let model = h.state.screen.session().editor.model(id).unwrap();
        let path = |asset: &String| level(h).assets[asset].path.clone();
        let all = model.materials.iter();
        all.map(|(part, asset)| (part.clone(), path(asset)))
            .collect()
    };
    let file = |part: &str| (part.to_owned(), MATERIAL.to_owned());
    for (label, wanted) in [
        ("Material", vec![file("")]),
        ("Material on “iron”", vec![file(""), file("iron")]),
    ] {
        h.click(Role::ComboBox, label);
        h.type_text("material.bsmat");
        h.key(Key::Enter);
        h.settle();
        assert_eq!(worn(&h), wanted, "{}", text(&h));
    }
    assert!(h.try_find(Role::ComboBox, "Material on “wood”").is_some());
    // Its panel lies in front of the level, which reads materials as it shows them.
    h.click(Role::Tab, "Chest");
    until(&mut h, "the material", |h| {
        h.state.screen.wearing().loaded().count() == 1
    });

    // It goes with the level, and nothing is lost on the way.
    h.state.screen.session_mut().save(false).unwrap();
    let saved = LevelDocument::load_from_path(&folder.0.join("levels/new.bslevel"));
    assert_eq!(saved.unwrap(), *level(&h));
    h.click(Role::Button, "Reset Material");
    h.settle();
    assert_eq!(worn(&h), [file("iron")]);
    h.key_with(ctrl(), Key::Z);
    assert_eq!(worn(&h).len(), 2);

    // What its panel says counts before it is saved.
    let changes = h.state.screen.wearing().changes();
    let Some(Editor::Material(panel)) = h.state.screen.editor_of(MATERIAL) else {
        panic!("the material is open");
    };
    panel.command("new_parameter");
    assert!(panel.is_dirty());
    until(&mut h, "the changed material", |h| {
        h.state.screen.wearing().changes() > changes
    });
    let wearing = h.state.screen.wearing();
    let session = h.state.screen.session();
    let parameters = wearing.parameters(session, id);
    assert_eq!(parameters["value"], [0.5]);
}
