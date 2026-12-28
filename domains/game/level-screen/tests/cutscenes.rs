//! Cutscenes are made beside the level that shows them, used through mouse and keyboard only.

use std::fs;
use std::time::{Duration, Instant};

use foundation::vec::{DVec3, Vec3};
use game_editor::session::Session;
use game_runtime::world::{GameOptions, STEP, View};
use game_script::{SequenceHost as _, SequenceRequest};
use level_screen::{Editor, LevelScreen, Request, ScreenOutput};
use live_link::level_document::{
    Asset, AssetKind, Camera, Components, Entity, LevelDocument, Light, LightKind, Model, Sequence,
};
use materials::MaterialFile;
use sequence::SequenceDef;
use sequence_screen::SequenceScreen;
use studio_ui::accesskit::Role;
use studio_ui::harness::Harness;
use studio_ui::{Key, Modifiers, PointerButton, Pos2, Rect, vec2};

mod common;

use common::Folder;

struct State {
    screen: LevelScreen,
    out: ScreenOutput,
    requests: Vec<Request>,
}

type Screen = Harness<State>;

const FILE: &str = "scenes/intro.bsseq";
const GUARD: u64 = 2;
const SCENE: u64 = 4;
const EYE: u64 = 5;

/// The guard goes two metres along x in two seconds, and the camera sees it from 6 m away.
const INTRO: &str = r#"{
    "format": "sequence", "version": 1, "length": 4,
    "roles": [
        {"name": "Guard", "position": [[[0, 0], [2, 2]], 0, 0]},
        {"name": "Eye", "position": [0, 1, 6]}
    ],
    "cuts": [{"at": 0, "camera": "Eye"}],
    "lines": [{"at": 0, "length": 2, "who": "Guard", "text": "Who is there?"}],
    "fade": [[2, 0], [4, 1]],
    "bars": 0.2
}"#;

/// A level with a cutscene, in the folder of the example game.
fn open(folder: &Folder) -> Screen {
    open_with(folder, INTRO, Components::default())
}

/// `guard` is what the guard has.
fn open_with(folder: &Folder, intro: &str, guard: Components) -> Screen {
    fs::create_dir_all(folder.0.join("scenes")).unwrap();
    fs::write(folder.0.join(FILE), intro).unwrap();
    let mut level = LevelDocument::new("Scene");
    let asset = Asset::from_file(&folder.0, AssetKind::Sequence, FILE).unwrap();
    level.assets.insert("intro".into(), asset);
    for (id, x) in [(1, -4.0), (GUARD, 0.0), (3, 4.0)] {
        let parts = match id {
            GUARD => guard.clone(),
            _ => Components::default(),
        };
        let entity = Entity::new(format!("Post {id}"), parts);
        level.entities.insert(id, entity.at([x, 0.0, 0.0]));
    }
    let mut scene = Sequence::new("intro");
    scene.roles = [("Guard".to_owned(), GUARD), ("Eye".to_owned(), EYE)].into();
    let parts = Components {
        sequence: Some(scene),
        ..Components::default()
    };
    level.entities.insert(SCENE, Entity::new("Scene", parts));
    let parts = Components {
        camera: Some(Camera {
            fov: 40.0,
            near: 0.1,
            far: 1000.0,
            active: false,
            ..Camera::default()
        }),
        ..Components::default()
    };
    let eye = Entity::new("Eye", parts).at([0.0, 5.0, 9.0]);
    level.entities.insert(EYE, eye);
    let session = Session::create(&folder.level().with_file_name("new.bslevel"), level).unwrap();
    let state = State {
        screen: LevelScreen::new(session),
        out: ScreenOutput::default(),
        requests: Vec::new(),
    };
    let mut h = Harness::new([1440.0, 1000.0], state, |ui, state| {
        state.screen.sound = false;
        state.out = state.screen.show(ui, None);
        state.requests.extend(state.out.request.clone());
    });
    until(&mut h, "the files", |h| {
        h.state.screen.session().loading() == 0 && !h.tree_text().contains("looking for files")
    });
    h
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

/// Selects the object that has the cutscene and opens the editor for it.
fn edit(h: &mut Screen) {
    h.click(Role::TreeItem, "Scene");
    h.click(Role::Button, "Edit Cutscene");
    h.settle();
}

fn view(h: &Screen) -> Rect {
    h.find(Role::Canvas, "3D view").rect
}

fn spot(h: &Screen, at: DVec3) -> Pos2 {
    let there = h.state.screen.viewport().view().unwrap().project(at);
    let [x, y] = there.expect("the place is in view");
    view(h).min + vec2(x as f32, y as f32)
}

/// Where something stands in the 3D view.
fn stands(h: &Screen, id: u64) -> DVec3 {
    let at = h.state.screen.session().editor.stands(id).translation;
    DVec3::from(at)
}

fn near(a: DVec3, b: [f64; 3]) -> bool {
    (a.x - b[0]).abs() + (a.y - b[1]).abs() + (a.z - b[2]).abs() < 1e-4
}

/// What the file would have if it was saved now.
fn def(h: &mut Screen) -> SequenceDef {
    scene(h).def()
}

fn scene(h: &mut Screen) -> &mut SequenceScreen {
    let Some(Editor::Sequence(scene)) = h.state.screen.editor_of(FILE) else {
        panic!("the cutscene is open");
    };
    scene
}

fn go(h: &mut Screen, time: &str) {
    let field = h.find(Role::TextInput, "Time").rect.center();
    h.double_click_at(field);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text(time);
    h.key(Key::Enter);
    h.settle();
}

#[test]
fn a_cutscene_is_made_from_the_menu() {
    let folder = Folder::new("cut-new");
    let mut h = open(&folder);
    h.click(Role::MenuItem, "Create");
    h.click(Role::MenuItem, "Cutscene…");
    h.click(Role::Button, "Make Cutscene");
    let path = folder.0.join("scenes/cutscene.bsseq");
    assert!(path.exists(), "{}", h.tree_text());
    assert!(h.try_find(Role::Canvas, "Timeline").is_some());
    assert!(h.try_find(Role::Canvas, "3D view").is_some());
    let made = fs::read_to_string(&path).unwrap();
    assert_eq!(
        SequenceDef::from_json(&made).unwrap(),
        SequenceDef::default()
    );
}

#[test]
fn the_level_shows_the_time_under_the_playhead_and_stays_as_it_is() {
    let folder = Folder::new("cut-time");
    let mut h = open(&folder);
    let before = h.state.screen.session().editor.level().clone();
    let revision = h.state.screen.session().editor.revision();
    edit(&mut h);
    // Both have to be seen at once.
    let (timeline, picture) = (h.find(Role::Canvas, "Timeline").rect, view(&h));
    assert!(
        timeline.top() >= picture.bottom(),
        "{timeline:?} {picture:?}"
    );
    assert!(picture.height() > 200.0, "{picture:?}");
    assert_eq!(h.unnamed_controls().len(), 0);
    let mut said = Vec::new();
    for (time, x) in [("1s", 1.0), ("2s", 2.0), ("0s", 0.0)] {
        go(&mut h, time);
        said.push((stands(&h, GUARD), x));
    }
    for (at, x) in said {
        assert!(near(at, [x, 0.0, 0.0]), "{at:?} instead of {x}");
    }
    go(&mut h, "2s");
    let editor = &h.state.screen.session().editor;
    assert_eq!((editor.revision(), editor.level()), (revision, &before));
    assert!(!scene(&mut h).is_dirty());

    // Nobody works on it any more, so everything is where the level has it.
    h.click(Role::Button, "Close intro.bsseq");
    assert!(near(stands(&h, GUARD), [0.0; 3]), "{:?}", stands(&h, GUARD));
    assert!(near(stands(&h, EYE), [0.0, 5.0, 9.0]));
    assert!(h.state.screen.cutscene().is_none());
}

#[test]
fn what_is_moved_in_the_view_becomes_keys_and_can_be_undone_there() {
    let folder = Folder::new("cut-keys");
    let mut h = open(&folder);
    let before = h.state.screen.session().editor.level().clone();
    edit(&mut h);
    go(&mut h, "1s");
    h.click(Role::Button, "Key What Is Moved");
    h.click(Role::TreeItem, "Post 2");
    let from = spot(&h, stands(&h, GUARD));
    let up = (spot(&h, stands(&h, GUARD) + DVec3::Y) - from).normalized();
    h.drag(from + up * 70.0, from + up * 110.0);
    h.settle();
    let now = stands(&h, GUARD);
    assert!(now.y > 0.1 && (now.x - 1.0).abs() < 1e-4, "{now:?}");
    let keys = |h: &mut Screen| def(h).roles[0].moves.position[1].0.len();
    let height = def(&mut h).roles[0].moves.position[1].at(1.0).unwrap();
    assert!((f64::from(height) - now.y).abs() < 1e-3, "{height} {now:?}");
    let many = keys(&mut h);
    assert_eq!(h.state.screen.session().editor.level(), &before);
    // Undoing where it was moved takes back the key, not something of the level.
    h.key_with(Modifiers::CTRL, Key::Z);
    h.settle();
    assert!(
        near(stands(&h, GUARD), [1.0, 0.0, 0.0]),
        "{:?}",
        stands(&h, GUARD)
    );
    assert!(keys(&mut h) <= many && !scene(&mut h).is_dirty());
    h.key_with(Modifiers::CTRL | Modifiers::SHIFT, Key::Z);
    h.settle();
    assert!((stands(&h, GUARD).y - now.y).abs() < 1e-4);
    assert_eq!(h.state.screen.session().editor.level(), &before);
}

#[test]
fn the_camera_of_a_cutscene_is_looked_through_and_flown() {
    let folder = Folder::new("cut-camera");
    let mut h = open(&folder);
    edit(&mut h);
    let own = h.state.screen.viewport().camera;
    h.click(Role::Button, "Look Through the Camera");
    h.settle();
    let through = h
        .state
        .screen
        .viewport()
        .through
        .expect("there is a camera");
    assert!(near(through.at, [0.0, 1.0, 6.0]), "{through:?}");
    assert!(
        (through.fov_y - 40f64.to_radians()).abs() < 1e-4,
        "{through:?}"
    );
    // The guard is in the middle of the picture, a metre below it.
    let middle = view(&h).center();
    let guard = spot(&h, DVec3::ZERO);
    assert!((guard.x - middle.x).abs() < 1.0 && guard.y > middle.y);

    // Closer with the wheel, with a key of it at this time.
    go(&mut h, "1s");
    h.click(Role::Button, "Key What Is Moved");
    let middle = view(&h).center();
    h.move_to(middle);
    h.wheel(vec2(0.0, 120.0));
    h.settle();
    let at = def(&mut h).roles[1].moves.position[2].at(1.0).unwrap();
    assert!(at < 5.99, "it is at {at}");
    let eye = stands(&h, EYE);
    assert!((eye.z - f64::from(at)).abs() < 1e-3, "{eye:?} {at}");
    // Looking around with the right button turns it.
    let turned = def(&mut h).roles[1].moves.turn[1].at(1.0).unwrap_or(0.0);
    h.button(PointerButton::Secondary, true);
    for step in 1..5 {
        h.move_to(middle + vec2(20.0 * step as f32, 0.0));
        h.frame();
    }
    h.button(PointerButton::Secondary, false);
    h.settle();
    let after = def(&mut h).roles[1].moves.turn[1].at(1.0).unwrap_or(0.0);
    assert!((after - turned).abs() > 0.5, "{turned} {after}");

    // From here on somebody looks from where they were.
    h.click(Role::Button, "Look Through the Camera");
    h.settle();
    assert!(h.state.screen.viewport().through.is_none());
    assert_eq!(h.state.screen.viewport().camera, own);
}

#[test]
fn a_camera_that_leans_to_its_side_keeps_that_while_it_is_flown() {
    let folder = Folder::new("cut-lean");
    let leans = INTRO.replace("[0, 1, 6]}", r#"[0, 1, 6], "turn": [0, 0, 20]}"#);
    let mut h = open_with(&folder, &leans, Components::default());
    edit(&mut h);
    h.click(Role::Button, "Look Through the Camera");
    h.click(Role::Button, "Key What Is Moved");
    h.settle();
    let lean = |h: &Screen| {
        let eye = h.state.screen.viewport().through.expect("a camera");
        let right = eye.forward.cross(DVec3::Y).try_normalize(1e-9).unwrap();
        let sky = right.cross(eye.forward);
        eye.up.dot(right).atan2(eye.up.dot(sky)).to_degrees()
    };
    assert!((lean(&h) + 20.0).abs() < 0.01, "{}", lean(&h));
    let middle = view(&h).center();
    h.move_to(middle);
    h.button(PointerButton::Secondary, true);
    for step in 1..5 {
        h.move_to(middle + vec2(30.0, 15.0) * step as f32);
        h.frame();
    }
    h.button(PointerButton::Secondary, false);
    h.settle();
    let turned = def(&mut h).roles[1].moves.turn[1].at(0.0).unwrap();
    assert!(turned.abs() > 1.0, "{turned}");
    assert!((lean(&h) + 20.0).abs() < 0.01, "{}", lean(&h));
}

#[test]
fn a_role_offers_what_the_game_can_change_of_it() {
    let folder = Folder::new("cut-looks");
    let light = Light {
        kind: LightKind::Point { range: 9.0 },
        color: [1.0; 3],
        intensity: 2.0,
        size: Light::SIZE,
        shadows: false,
    };
    let guard = Components {
        light: Some(light),
        ..Components::default()
    };
    let mut h = open_with(&folder, INTRO, guard);
    edit(&mut h);
    // The list of objects is higher up than that of the roles, and may have the same name.
    let choose = |h: &mut Screen, role: &str| {
        let all = h.nodes().iter();
        let rows = all.filter(|node| node.role == Role::TreeItem && node.name == role);
        let row = rows.map(|node| node.rect.center());
        let row = row.max_by(|a, b| a.y.total_cmp(&b.y)).expect("the role");
        assert!(row.y > view(h).bottom(), "{role} is a role at {row}");
        h.click_at(row);
    };
    let offered = |h: &mut Screen, role: &str| {
        choose(h, role);
        h.settle();
        h.click(Role::ComboBox, "New Track For");
        h.settle();
        let options = h.nodes().iter().filter(|n| n.role == Role::ListBoxOption);
        let known = |name: &&str| *name != "Choose…";
        let names: Vec<String> = (options.map(|node| node.name.as_str()))
            .filter(|name| !name.contains(' '))
            .filter(known)
            .map(str::to_owned)
            .collect();
        h.key(Key::Escape);
        h.settle();
        names
    };
    let lamp = offered(&mut h, "Guard");
    assert_eq!(
        lamp,
        [
            "visible",
            "light",
            "light.color",
            "light.intensity",
            "light.range"
        ]
    );
    h.click(Role::Button, "Close Guard");
    h.settle();
    assert_eq!(
        offered(&mut h, "Eye"),
        ["visible", "camera.fov", "camera.focus", "camera.stop"]
    );
    h.click(Role::Button, "Open Guard");
    h.settle();

    // It begins with what the level has. The list is not high enough to show it at once.
    choose(&mut h, "Guard");
    h.click(Role::ComboBox, "New Track For");
    h.settle();
    h.click(Role::ListBoxOption, "light.intensity");
    h.settle();
    assert_eq!(def(&mut h).roles[0].values[0].of, "light.intensity");
    let search = h.find(Role::TextInput, "Search Tracks").rect.center();
    h.click_at(search);
    h.type_text("intensity");
    h.settle();
    let value = h.find(Role::SpinButton, "Guard light.intensity").number;
    assert_eq!(value, Some(2.0));
}

#[test]
fn a_cutscene_changes_the_parameters_of_a_material() {
    let folder = Folder::new("cut-material");
    let pulse = materials::READY_MADE.iter();
    let pulse = pulse.clone().find(|ready| ready.name == "pulsing_lines");
    let pulse = pulse.expect("it is ready made").text;
    fs::write(folder.0.join("pulse.bsmat"), pulse).unwrap();
    let MaterialFile::Nodes(def) = MaterialFile::from_json(pulse).unwrap() else {
        panic!("it has no nodes");
    };
    let mut h = open(&folder);
    let session = h.state.screen.session_mut();
    let door = session.use_file("models/door.glb", "Model", 1).unwrap();
    let pulse = session.use_file("pulse.bsmat", "Material", 1).unwrap();
    (session.editor)
        .change_components("Model", None, &[GUARD], |_, parts| {
            let mut model = Model::new(door.clone());
            model.materials.insert(String::new(), pulse.clone());
            parts.model = Some(model);
        })
        .unwrap();
    until(&mut h, "the material", |h| {
        h.state.screen.wearing().loaded().count() == 1
    });
    edit(&mut h);
    let known: Vec<_> = (def.parameters.iter())
        .filter(|parameter| !parameter.kind.numbers().is_empty())
        .collect();
    assert!(known.len() > 1);
    let session = h.state.screen.session();
    let found = h.state.screen.wearing().parameters(session, GUARD);
    assert_eq!(found.len(), known.len());

    let rows = h.nodes().iter().filter(|n| n.name == "Guard");
    let row = rows.map(|node| node.rect.center());
    let row = row.max_by(|a, b| a.y.total_cmp(&b.y)).expect("the role");
    h.click_at(row);
    h.settle();
    let number = known.iter().find(|p| p.kind.numbers().len() == 1).unwrap();
    let name = format!("material.{}", number.name);
    h.click(Role::ComboBox, "New Track For");
    h.settle();
    h.click(Role::ListBoxOption, &name);
    h.settle();
    let search = h.find(Role::TextInput, "Search Tracks").rect.center();
    h.click_at(search);
    h.type_text(&number.name);
    h.settle();
    // Without a key it shows what the file has.
    let field = format!("Guard {name}");
    let shown = h.find(Role::SpinButton, &field).number.expect("a number");
    let usual = number.kind.numbers()[0];
    assert!((shown as f32 - usual).abs() < 0.01, "{shown} for {usual}");
    assert_eq!(h.state.screen.session().editor.given(GUARD), []);
    let at = h.find(Role::SpinButton, &field).rect.center();
    h.double_click_at(at);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text("3");
    h.key(Key::Enter);
    h.settle();
    let made = def_of(&mut h, &name);
    assert_eq!(made, 3.0);
    let editor = &h.state.screen.session().editor;
    let given = editor.given(GUARD);
    assert_eq!(given.len(), 1);
    assert_eq!(&*given[0].name, number.name);
    assert_eq!(given[0].numbers[0], made);
}

/// The first key of a value of the guard.
fn def_of(h: &mut Screen, of: &str) -> f32 {
    let values = &def(h).roles[0].values;
    let value = values.iter().find(|value| value.of == of);
    value.expect("the track").parts[0].at(0.0).unwrap()
}

#[test]
fn a_game_starts_with_the_level_as_it_is() {
    let folder = Folder::new("cut-play");
    let mut h = open(&folder);
    edit(&mut h);
    go(&mut h, "2s");
    assert!(near(stands(&h, GUARD), [2.0, 0.0, 0.0]));
    h.key(Key::F5);
    h.settle();
    let (game, _) = h.state.screen.game().expect("the game runs");
    let guard = game.world().entities().get(GUARD).unwrap();
    assert_eq!(
        guard.world().translation.x,
        0.0,
        "nothing started the cutscene"
    );
    assert!(h.state.screen.cutscene().is_none());
    assert!(near(stands(&h, GUARD), [0.0; 3]));
    h.key(Key::F5);
    h.settle();
    assert!(h.state.screen.game().is_none());
    assert!(near(stands(&h, GUARD), [2.0, 0.0, 0.0]), "it shows again");
}

#[test]
fn a_mark_can_be_made_and_saved_with_the_keyboard_beside_a_level() {
    let folder = Folder::new("cut-mark");
    let mut h = open(&folder);
    edit(&mut h);
    go(&mut h, "1s");
    let lanes = h.find(Role::Canvas, "Timeline").rect;
    h.click_at(lanes.right_bottom() - vec2(30.0, 30.0));
    h.key(Key::M);
    h.settle();
    let marks = def(&mut h).marks;
    assert_eq!(marks.len(), 1, "{}", h.tree_text());
    assert!((marks[0].at - 1.0).abs() < 1e-4);
    h.key_with(Modifiers::CTRL, Key::S);
    h.settle();
    assert!(!scene(&mut h).is_dirty());
    let text = fs::read_to_string(folder.0.join(FILE)).unwrap();
    assert_eq!(SequenceDef::from_json(&text).unwrap(), def(&mut h));
}

/// Two cameras that move, that of the game, and everything that covers a picture.
const FILM: &str = r#"{
    "format": "sequence", "version": 1, "length": 4,
    "roles": [
        {"name": "Guard", "position": [[[0, 0], [4, 3]], 0, 0], "turn": [0, [[0, 0], [4, 90]], 0]},
        {"name": "Eye", "position": [[[0, 0], [4, 5]], 1, 6], "turn": [0, [[0, 0], [4, 50]], 8],
         "values": [{"of": "camera.fov", "parts": [[[0, 40], [4, 20]]]},
                    {"of": "camera.focus", "parts": [[[0, 2], [4, 9]]]}]}
    ],
    "cuts": [{"at": 0.4, "camera": "Eye"}, {"at": 1.5, "blend": 1}, {"at": 3, "camera": "Eye", "blend": 0.7}],
    "lines": [{"at": 0.5, "length": 2, "who": "Guard", "text": "Who is there?"},
              {"at": 1, "length": 1, "text": "Nobody"}],
    "fade": [[0, 1], [1, 0], [3, 0.2], [4, 1]], "fade_color": [0.5, 0, 0.2],
    "bars": [[0, 0], [2, 0.3]]
}"#;

/// Whoever works on a cutscene sees what players will see, at every time of it.
#[test]
fn the_editor_shows_what_the_game_shows() {
    let folder = Folder::new("cut-same");
    // The game has a camera of its own, which goes along with the guard.
    let own = Camera {
        fov: 70.0,
        near: 0.2,
        far: 500.0,
        focus: Some(4.0),
        active: true,
        ..Camera::default()
    };
    let guard = Components {
        camera: Some(own),
        ..Components::default()
    };
    let mut h = open_with(&folder, FILM, guard);
    let session = h.state.screen.session_mut();
    let mut game = session.play(GameOptions::default()).unwrap();
    edit(&mut h);
    h.click(Role::Button, "Look Through the Camera");
    h.settle();
    let mut mixed = 0;
    for tenth in 0..40 {
        let time = f64::from(tenth) / 10.0;
        // The game stands still at this time.
        let request = SequenceRequest {
            from: time,
            speed: Some(0.0),
            ..SequenceRequest::default()
        };
        game.world_mut().play_sequence(SCENE, request).unwrap();
        for _ in 0..3 {
            game.frame(STEP).unwrap();
        }
        assert_eq!(game.world().sequence(SCENE).unwrap().time, time);
        go(&mut h, &format!("{time}s"));
        let screen = &h.state.screen;
        let (mine, theirs) = (screen.scene_view().expect("a camera"), game.picture().view);
        let far = |a: Vec3, b: Vec3| (a - b).length();
        let apart = |a: &View, b: &View| {
            let places = far(a.eye, b.eye) + far(a.forward, b.forward) + far(a.up, b.up);
            let lens = (a.fov_y - b.fov_y).abs() + (a.near - b.near).abs() + (a.far - b.far).abs();
            let [x, y] = [a, b].map(|view| view.focus.expect("it is sharp somewhere"));
            places + lens + (x.distance - y.distance).abs() + (x.stop - y.stop).abs()
        };
        assert!(
            apart(&mine, &theirs) < 1e-3,
            "at {time}: {mine:?} {theirs:?}"
        );
        let cover = game.world().screen().cover();
        let shown = screen.scene_cover().expect("a cutscene shows");
        assert_eq!(
            (shown.bars, &shown.lines),
            (cover.bars, &cover.lines),
            "at {time}"
        );
        assert_eq!(shown.fade.1, cover.fade.1, "at {time}");
        // Nothing has no colour.
        if cover.fade.1 > 0.0 {
            assert_eq!(shown.fade.0, cover.fade.0, "at {time}");
        }
        let guard = game
            .world()
            .entities()
            .get(GUARD)
            .unwrap()
            .world()
            .translation;
        assert!(
            near(stands(&h, GUARD), DVec3::from(guard).to_array()),
            "at {time}"
        );
        let eyes = [GUARD, EYE].map(|id| stands(&h, id));
        let between = eyes
            .iter()
            .all(|eye| (DVec3::from(mine.eye) - *eye).length() > 0.05);
        mixed += usize::from(between);
    }
    assert!(
        (8..=18).contains(&mixed),
        "{mixed} times between two cameras"
    );
}
