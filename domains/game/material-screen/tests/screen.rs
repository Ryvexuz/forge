//! The material editor, used through mouse and keyboard only.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use material_screen::{Chosen, Files, MaterialScreen, On};
use materials::{MaterialDef, MaterialFile, ParameterKind, READY_MADE, Value, Wire};
use studio_ui::accesskit::Role;
use studio_ui::egui::Event;
use studio_ui::harness::Harness;
use studio_ui::{Key, Modifiers, Pos2, Rect, pos2, vec2};

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const PATH: &str = "materials/new.bsmat";

/// A project with a new material and a picture.
fn folder(name: &str) -> Folder {
    let id = std::process::id();
    let to = std::env::temp_dir().join(format!("forge-material-screen-{name}-{id}"));
    let _ = fs::remove_dir_all(&to);
    fs::create_dir_all(to.join("materials")).unwrap();
    fs::create_dir_all(to.join("textures")).unwrap();
    material_screen::create(&to, PATH).unwrap();
    fs::write(to.join("textures/broken one.png"), b"no picture").unwrap();
    Folder(to.canonicalize().unwrap())
}

type Screen = Harness<MaterialScreen>;

fn open_file(folder: &Folder, path: &str) -> Screen {
    let screen = MaterialScreen::open(&folder.0, path).unwrap();
    let pictures = ["textures/broken one.png".to_owned()];
    let materials = [PATH.to_owned(), "materials/other.bsmat".to_owned()];
    let mut h = Harness::new([1500.0, 1400.0], screen, move |ui, screen| {
        let files = Files {
            pictures: &pictures,
            models: &[],
            materials: &materials,
            sounds: &[],
            effects: &[],
        };
        screen.show(ui, &files, None);
    });
    h.frame();
    h
}

fn open(folder: &Folder) -> Screen {
    open_file(folder, PATH)
}

fn def(h: &Screen) -> &MaterialDef {
    h.state.nodes().unwrap()
}

fn fill(h: &mut Screen, name: &str, value: &str) {
    let at = h.find(Role::SpinButton, name).rect.center();
    h.double_click_at(at);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text(value);
    h.key(Key::Enter);
}

fn write(h: &mut Screen, role: Role, name: &str, text: &str) {
    h.click(role, name);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text(text);
}

fn choose(h: &mut Screen, name: &str, option: &str) {
    h.click(Role::ComboBox, name);
    h.click(Role::ListBoxOption, option);
}

/// Waits for files or for a thread.
fn until(h: &mut Screen, what: &str, done: impl Fn(&Screen) -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    h.frame();
    while !done(h) {
        assert!(Instant::now() < end, "waited too long: {what}");
        std::thread::sleep(Duration::from_millis(5));
        h.frame();
    }
}

fn canvas(h: &Screen) -> Rect {
    h.find(Role::Canvas, "Nodes").rect
}

/// Puts the keyboard on the canvas, at a place where nothing is.
fn to_canvas(h: &mut Screen) -> Pos2 {
    let area = canvas(h);
    let at = area.left_bottom() + vec2(60.0, -40.0);
    h.click_at(at);
    at
}

/// Adds a node by typing a part of its name.
fn add(h: &mut Screen, like: &str) -> u32 {
    let before: Vec<u32> = def(h).nodes.iter().map(|node| node.id).collect();
    h.key(Key::A);
    h.frame();
    h.type_text(like);
    h.key(Key::Enter);
    h.frame();
    let mut new = def(h).nodes.iter().filter(|n| !before.contains(&n.id));
    new.next()
        .unwrap_or_else(|| panic!("no node for {like}"))
        .id
}

fn node(h: &Screen, name: &str) -> Rect {
    h.find(Role::Button, &format!("Node {name}")).rect
}

/// The middle of a row below the head of a node, on its left or right edge.
fn port(h: &Screen, name: &str, row: usize, right: bool) -> Pos2 {
    let rect = node(h, name);
    let zoom = rect.width() / 188.0;
    let x = if right { rect.right() } else { rect.left() };
    pos2(x, rect.top() + (26.0 + 20.0 * row as f32 + 10.0) * zoom)
}

fn wire(node: u32, output: &str) -> Wire {
    Wire {
        node,
        output: output.to_owned(),
    }
}

#[test]
fn everything_shows_and_little_room_is_enough() {
    let folder = folder("names");
    let mut h = open(&folder);
    assert_eq!(h.state.trial().problem, None);
    assert_eq!(h.state.fault(), None);
    for (width, least) in [(1500.0, 600.0), (900.0, 300.0), (640.0, 250.0)] {
        h.resize([width, 760.0]);
        h.wait(0.5);
        let nodes = canvas(&h);
        assert!(nodes.width() >= least, "{width}: {nodes}");
        assert!(nodes.right() <= width, "{width}: {nodes}");
        let unnamed = h.unnamed_controls();
        assert!(unnamed.is_empty(), "{width}: {unnamed:?}");
    }
    h.resize([1500.0, 1400.0]);
    h.wait(0.5);
    for (_, on) in On::ALL {
        let mut setting = h.state.trial().setting().clone();
        setting.on = on;
        h.state.try_on(setting);
        h.frame();
        assert_eq!(h.state.trial().problem, None);
        let scene = h.state.trial().scene().unwrap();
        assert_eq!(scene.materials.len(), 1);
        assert!(scene.figure.is_some_and(|figure| figure.dresses.len() == 1));
    }
    assert!(!h.state.is_dirty(), "looking changes nothing");
}

#[test]
fn nodes_are_found_by_typing_and_connected_with_the_keyboard() {
    let folder = folder("keyboard");
    let mut h = open(&folder);
    to_canvas(&mut h);
    let noise = add(&mut h, "nois");
    assert_eq!(def(&h).node(noise).unwrap().kind, "noise");
    assert_eq!(h.state.undo_label(), Some("Add Noise"));
    assert_eq!(*h.state.chosen(), Chosen::Nodes([noise].into()));

    // Everything about the node is in the properties, and in words.
    fill(&mut h, "How Often per Metre", "4");
    choose(&mut h, "Style", "cells");
    let known = def(&h).node(noise).unwrap();
    assert_eq!(known.set["scale"], Value::Number(4.0));
    assert_eq!(known.text("style"), "cells");

    // Nothing chosen shows what the material takes.
    to_canvas(&mut h);
    assert_eq!(*h.state.chosen(), Chosen::Material);
    choose(
        &mut h,
        "Roughness from",
        &format!("Noise {noise} · Of the Cell"),
    );
    assert_eq!(def(&h).output.wires["roughness"], wire(noise, "cell"));
    assert!(
        h.try_find(Role::SpinButton, "Roughness value").is_none(),
        "a wire says what it is"
    );
    // A circle is not offered.
    h.state.choose(Chosen::Nodes([noise].into()));
    h.frame();
    h.click(Role::ComboBox, "Layers from");
    let own = format!("Noise {noise} · Result");
    assert!(h.try_find(Role::ListBoxOption, &own).is_none());
    h.key(Key::Escape);
    let loaded = h.state.trial().loaded().unwrap();
    assert!(loaded.compiled.text.contains("graph_cells"));

    while let Some(step) = h.state.undo_label().map(str::to_owned) {
        h.state.command("undo");
        h.frame();
        assert_ne!(h.state.undo_label(), Some(step.as_str()), "{step}");
    }
    assert_eq!(*def(&h), MaterialDef::default());
}

#[test]
fn wires_are_dragged_and_a_free_end_offers_what_fits() {
    let folder = folder("wires");
    let mut h = open(&folder);
    let free = to_canvas(&mut h);
    let color = add(&mut h, "color");
    let name = format!("Color {color}");
    // Away from the result, so that its rows are free.
    let from = node(&h, &name).center_top() + vec2(0.0, 8.0);
    h.drag(from, free + vec2(120.0, -200.0));
    assert_eq!(h.state.undo_label(), Some("Move"));

    // The result has no outputs, and its first input is its color.
    let (out, into) = (port(&h, &name, 0, true), port(&h, "Material", 0, false));
    h.drag(out, into);
    assert_eq!(def(&h).output.wires["color"], wire(color, "out"));

    // Taken off and put on another one, in one step.
    let glow = port(&h, "Material", 5, false);
    h.drag(into, glow);
    assert!(!def(&h).output.wires.contains_key("color"));
    assert_eq!(def(&h).output.wires["glow"], wire(color, "out"));
    h.state.command("undo");
    h.frame();
    assert_eq!(def(&h).output.wires.len(), 1);
    assert!(def(&h).output.wires.contains_key("color"));
    // Escape gives up.
    h.drag_hold(into, glow);
    h.key(Key::Escape);
    h.release();
    assert!(def(&h).output.wires.contains_key("color"));
    // Dropped on nothing it is gone.
    h.drag(into, free + vec2(0.0, -20.0));
    assert!(def(&h).output.wires.is_empty());

    // From an output into nothing: what is picked from the list is connected.
    let out = port(&h, &name, 0, true);
    h.drag(out, free + vec2(200.0, 0.0));
    h.frame();
    h.type_text("vertex color");
    h.frame();
    assert!(
        h.try_find(Role::ListBoxOption, "Vertex Color").is_none(),
        "takes nothing"
    );
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text("saturation");
    h.key(Key::Enter);
    h.frame();
    let new = def(&h).nodes.last().unwrap();
    assert_eq!((new.kind.as_str(), new.wires.len()), ("saturation", 1));
    assert_eq!(new.wires.values().next(), Some(&wire(color, "out")));

    // From an input: a new parameter takes over what it was, and its limits.
    let rough = port(&h, "Material", 3, false);
    h.drag(rough, free + vec2(20.0, -60.0));
    h.frame();
    h.type_text("new parameter");
    h.key(Key::Enter);
    h.frame();
    let made = &def(&h).parameters[0];
    assert_eq!(made.name, "roughness");
    let ParameterKind::Number { value, range } = made.kind else {
        panic!("{made:?}");
    };
    assert_eq!((value, range), (0.5, Some([0.0, 1.0])));
    assert!(def(&h).output.wires.contains_key("roughness"));
    assert_eq!(*h.state.chosen(), Chosen::Parameter("roughness".to_owned()));
}

#[test]
fn parts_are_copied_noted_and_deleted() {
    let folder = folder("parts");
    let mut h = open(&folder);
    to_canvas(&mut h);
    let noise = add(&mut h, "noise");
    let mix = add(&mut h, "mix");
    h.state.choose(Chosen::Nodes([mix].into()));
    h.frame();
    choose(&mut h, "Share from", &format!("Noise {noise} · Result"));

    // The keyboard is on the canvas again, and both are chosen.
    to_canvas(&mut h);
    h.key_with(Modifiers::CTRL, Key::A);
    let Chosen::Nodes(all) = h.state.chosen().clone() else {
        panic!("nothing is chosen");
    };
    assert_eq!(all.len(), 3, "with the result");
    h.state.choose(Chosen::Nodes([noise, mix].into()));
    h.frame();
    h.key(Key::C);
    h.frame();
    assert_eq!(*h.state.chosen(), Chosen::Note(0));
    let note = def(&h).notes[0].clone();
    for id in [noise, mix] {
        let at = def(&h).node(id).unwrap().at;
        assert!(at[0] > note.at[0] && at[1] > note.at[1], "{note:?}");
    }
    write(&mut h, Role::TextInput, "Text", "Where rust is");
    h.key(Key::Enter);
    assert_eq!(def(&h).notes[0].text, "Where rust is");
    // Whoever moves a note moves what is in it.
    let before = def(&h).node(mix).unwrap().at;
    let head = h.find(Role::Button, "Note 1: Where rust is").rect.center();
    h.drag(head, head + vec2(-80.0, 80.0));
    assert_ne!(def(&h).node(mix).unwrap().at, before);

    // Windows tell of copying besides the keys.
    to_canvas(&mut h);
    h.state.choose(Chosen::Nodes([noise, mix].into()));
    h.frame();
    h.event(Event::Copy);
    h.frame();
    h.event(Event::Paste(String::new()));
    h.frame();
    assert!(h.state.problem().is_some(), "that is no material");
    h.state.command("duplicate");
    h.frame();
    let nodes = &def(&h).nodes;
    assert_eq!(nodes.len(), 4);
    let copied = nodes.iter().rfind(|node| node.kind == "mix").unwrap();
    let from = copied.wires["share"].node;
    assert_ne!(from, noise, "its own noise");
    assert_eq!(def(&h).node(from).unwrap().kind, "noise");
    h.key(Key::Delete);
    assert_eq!(def(&h).nodes.len(), 2);
    h.state.command("arrange");
    h.frame();
    let at = |id| def(&h).node(id).unwrap().at[0];
    assert!(at(noise) < at(mix), "from left to right");
}

#[test]
fn constants_become_parameters_that_keep_their_limits() {
    let folder = folder("parameters");
    let mut h = open(&folder);
    to_canvas(&mut h);
    let number = add(&mut h, "number");
    write(&mut h, Role::TextInput, "Name", "Rust");
    h.key(Key::Enter);
    fill(&mut h, "Value", "0.25");
    h.state.command("make_parameter");
    h.frame();
    assert_eq!(*h.state.chosen(), Chosen::Parameter("Rust".to_owned()));
    assert_eq!(def(&h).node(number).unwrap().kind, "parameter");
    h.click(Role::CheckBox, "Has limits");
    fill(&mut h, "Value value", "5");
    let rust = def(&h).parameter("Rust").unwrap().kind.clone();
    let ParameterKind::Number { value, range } = rust else {
        panic!("{rust:?}");
    };
    assert_eq!((value, range), (1.0, Some([0.0, 1.0])));

    // Nodes follow another name, and two never share one.
    write(&mut h, Role::TextInput, "Name", "Wear");
    h.key(Key::Enter);
    h.frame();
    assert_eq!(def(&h).node(number).unwrap().text("name"), "Wear");
    h.click(Role::Button, "New Parameter");
    let name = def(&h).parameters[1].name.clone();
    assert_eq!(*h.state.chosen(), Chosen::Parameter(name.clone()));
    h.frame();
    write(&mut h, Role::TextInput, "Name", "Wear");
    h.key(Key::Enter);
    assert_eq!(def(&h).parameters[1].name, name);
    assert!(h.state.problem().is_some());
    // Without its parameter a node has nothing to say.
    h.state.choose(Chosen::Parameter("Wear".to_owned()));
    h.state.command("delete");
    h.frame();
    assert!(def(&h).nodes.is_empty());
    assert_eq!(def(&h).parameters.len(), 1);
}

#[test]
fn numbers_need_no_new_shader_and_mistakes_name_their_node() {
    let folder = folder("faults");
    let mut h = open(&folder);
    let text = |h: &Screen| h.state.trial().loaded().unwrap().compiled.text.clone();
    let before = text(&h);
    let changes = h.state.trial().view.changes;
    fill(&mut h, "Roughness value", "0.2");
    assert_eq!(def(&h).output.set["roughness"], Value::Number(0.2));
    assert_eq!(text(&h), before, "the same shader");
    assert!(h.state.trial().view.changes > changes, "drawn again");

    to_canvas(&mut h);
    let code = add(&mut h, "own code");
    write(
        &mut h,
        Role::MultilineTextInput,
        "Code",
        "return x + nothing;",
    );
    // The field counts once somebody leaves it.
    to_canvas(&mut h);
    choose(
        &mut h,
        "Metallic from",
        &format!("Own Code {code} · Result"),
    );
    until(&mut h, "what the compiler says", |h| {
        h.state.fault().is_some()
    });
    let fault = h.state.fault().unwrap().clone();
    assert_eq!(fault.node, Some(code), "{fault:?}");
    assert!(fault.text.contains("nothing"), "{fault:?}");
    let told = h.find(Role::Button, &format!("Node Own Code {code}"));
    assert_eq!(told.description.as_deref(), Some(fault.text.as_str()));

    h.state.choose(Chosen::Nodes([code].into()));
    h.frame();
    write(&mut h, Role::MultilineTextInput, "Code", "return x + 0.5;");
    to_canvas(&mut h);
    until(&mut h, "no fault", |h| h.state.fault().is_none());
}

#[test]
fn every_ready_made_material_is_one_step() {
    let folder = folder("ready");
    let mut h = open(&folder);
    assert!(READY_MADE.len() >= 5);
    for ready in READY_MADE {
        h.click(Role::Button, ready.title);
        h.frame();
        let made = MaterialFile::from_json(ready.text).unwrap();
        assert_eq!(*h.state.material(), made, "{}", ready.title);
        assert_eq!(h.state.trial().problem, None, "{}", ready.title);
        assert_eq!(h.state.fault(), None, "{}", ready.title);
        assert_eq!(h.state.undo_label(), Some(ready.title));
        assert!(h.unnamed_controls().is_empty(), "{}", ready.title);
        // All of its nodes are in view.
        let area = canvas(&h);
        h.frame();
        for node in def(&h).all() {
            let name = match node.id {
                0 => "Node Material".to_owned(),
                id => format!(" {id}"),
            };
            let shown = h.nodes().iter().any(|known| {
                known.name.starts_with("Node ")
                    && known.name.ends_with(name.as_str())
                    && area.intersects(known.rect)
            });
            assert!(shown, "{}: {name}", ready.title);
        }
        h.state.command("undo");
        h.frame();
        assert_eq!(*def(&h), MaterialDef::default());
    }
    assert!(!h.state.is_dirty());
}

#[test]
fn an_instance_only_has_values() {
    let folder = folder("instance");
    let mut h = open(&folder);
    let lines = READY_MADE.iter().find(|r| r.name == "pulsing_lines");
    h.click(Role::Button, lines.unwrap().title);
    h.state.save().unwrap();
    h.click(Role::Button, "Make an Instance of This");
    let made = h.state.take_wanted().unwrap();
    assert_eq!(made, "materials/new_2.bsmat");
    assert_eq!(h.state.take_wanted(), None);
    let parameters = def(&h).parameters.clone();
    drop(h);

    let mut h = open_file(&folder, &made);
    until(&mut h, "what it is of", |h| {
        h.state.trial().whole().is_some()
    });
    assert!(h.state.nodes().is_none());
    assert!(h.try_find(Role::Canvas, "Nodes").is_none());
    assert!(h.unnamed_controls().is_empty());
    let number = parameters.iter().find_map(|p| match p.kind {
        ParameterKind::Number { value, .. } => Some((p.name.clone(), value)),
        _ => None,
    });
    let (name, usual) = number.unwrap();
    let before = h.state.trial().loaded().unwrap().compiled.text.clone();
    fill(&mut h, &format!("{name} value"), "0.75");
    let MaterialFile::Instance(instance) = h.state.material() else {
        panic!("it has nodes");
    };
    assert_eq!(instance.of, "new.bsmat");
    assert_eq!(instance.values.len(), 1);
    let shown = |h: &Screen| {
        let whole = h.state.trial().whole().unwrap();
        whole.parameter(&name).unwrap().kind.numbers()[0]
    };
    h.frame();
    assert_ne!(shown(&h), usual);
    let after = h.state.trial().loaded().unwrap().compiled.text.clone();
    assert_eq!(before, after, "instances share their shader");
    h.click(Role::Button, &format!("{name} as Before"));
    h.frame();
    assert_eq!(shown(&h), usual);
    h.click(Role::Button, "Open Its Nodes");
    assert_eq!(h.state.take_wanted().as_deref(), Some(PATH));
}

#[test]
fn pictures_are_named_from_the_folder_of_the_material() {
    let folder = folder("pictures");
    let mut h = open(&folder);
    to_canvas(&mut h);
    let id = add(&mut h, "picture");
    choose(&mut h, "Picture", "broken one.png");
    let named = |h: &Screen| def(h).node(id).unwrap().text("picture").to_owned();
    assert_eq!(named(&h), "../textures/broken%20one.png");
    to_canvas(&mut h);
    h.frame();
    choose(&mut h, "Color from", &format!("Picture {id} · Color"));
    until(&mut h, "the picture", |h| !h.state.trial().waiting());
    let problem = h.state.trial().problem.clone().unwrap();
    assert!(problem.contains("textures/broken one.png"), "{problem}");
    h.state.choose(Chosen::Nodes([id].into()));
    h.frame();
    h.click(Role::Button, "Reset Picture");
    h.frame();
    assert_eq!(named(&h), "");
    assert_eq!(h.state.trial().problem, None);
}

#[test]
fn what_is_made_is_saved_and_found_again() {
    let folder = folder("saved");
    let mut h = open(&folder);
    choose(&mut h, "Covers", "With holes");
    fill(&mut h, "Hole below alpha value", "0.3");
    h.click(Role::CheckBox, "Without light");
    to_canvas(&mut h);
    add(&mut h, "noise");
    assert!(h.state.is_dirty());
    h.state.save().unwrap();
    assert!(!h.state.is_dirty());
    let again = MaterialScreen::open(&folder.0, PATH).unwrap();
    assert_eq!(again.material(), h.state.material());
    let refused = material_screen::create(&folder.0, PATH);
    assert!(refused.unwrap_err().contains("already there"));
}
