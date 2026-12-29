//! The graph editor, used through mouse and keyboard only.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use animation_core::graph_def::{CompareOp, DangleDef, GraphDef, MotionDef, WarpDef};
use graph_screen::{Chosen, GraphScreen};
use studio_ui::accesskit::Role;
use studio_ui::egui::RawInput;
use studio_ui::harness::Harness;
use studio_ui::{Key, Modifiers, Pos2, pos2, vec2};

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A project with the guard of the example game and its graph.
fn folder(name: &str) -> Folder {
    let id = std::process::id();
    let to = std::env::temp_dir().join(format!("forge-graph-screen-{name}-{id}"));
    let _ = fs::remove_dir_all(&to);
    fs::create_dir_all(to.join("models")).unwrap();
    let guard = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../platform/game-script/examples/key_and_door/models/guard.glb");
    fs::copy(guard, to.join("models/guard.glb")).unwrap();
    fs::write(to.join("models/guard.bsanim"), GRAPH).unwrap();
    Folder(to.canonicalize().unwrap())
}

const PATH: &str = "models/guard.bsanim";
const GRAPH: &str = r#"{
  "format": "animation-graph", "version": 1,
  "parameters": [{ "name": "speed", "type": "float" }, { "name": "hit", "type": "trigger" }],
  "clips": [{ "name": "idle" }, { "name": "walk", "events": [{ "name": "step", "time": 0.1 }] }],
  "machines": [{
    "name": "body", "entry": "stand",
    "states": [
      { "name": "stand", "clip": "idle", "at": [0, 0] },
      { "name": "go", "clip": "walk", "at": [320, 0] }
    ],
    "transitions": [
      { "from": "stand", "to": "go", "when": [{ "param": "speed", "op": ">", "value": 0.5 }] }
    ]
  }],
  "layers": [{ "name": "base", "machine": "body" }]
}"#;

type Screen = Harness<GraphScreen>;

fn open(folder: &Folder) -> Screen {
    let mut screen = GraphScreen::open(&folder.0, PATH).unwrap();
    screen.try_on(Some("models/guard.glb".to_owned()));
    let models = ["models/guard.glb".to_owned()];
    let mut h = Harness::new([1280.0, 800.0], screen, move |ui, screen| {
        screen.show(ui, &models, None);
    });
    let end = Instant::now() + Duration::from_secs(60);
    while h.state.trial().waiting() || h.state.trial().model().is_none() {
        assert!(Instant::now() < end, "waited too long for the figure");
        std::thread::sleep(Duration::from_millis(5));
        h.frame();
    }
    h.frame();
    h
}

fn state(h: &Screen, name: &str) -> Pos2 {
    h.find(Role::Button, &format!("State {name}")).rect.center()
}

/// Where new transitions start.
fn port(h: &Screen, name: &str) -> Pos2 {
    let rect = h.find(Role::Button, &format!("State {name}")).rect;
    pos2(rect.right(), rect.center().y)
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

fn running(h: &Screen) -> String {
    let moves = h.state.trial().animation().expect("the graph fits");
    moves.state("body").unwrap().to_owned()
}

#[test]
fn everything_shows_and_has_a_name() {
    let folder = folder("names");
    let mut h = open(&folder);
    assert_eq!(h.state.trial().problem, None);
    let tree = h.tree_text();
    for name in [
        "State stand",
        "State go",
        "Transition stand to go",
        "Clip walk",
    ] {
        assert!(tree.contains(name), "no {name}\n{tree}");
    }
    for part in [
        "Machine body",
        "Layer base",
        "Parameter speed",
        "Parameter hit",
        "Clip walk",
        "State go",
        "Transition stand to go",
        "Graph Figure",
    ] {
        h.click(Role::Button, part);
        assert_eq!(
            h.unnamed_controls().len(),
            0,
            "{part}: {:?}",
            h.unnamed_controls()
        );
    }
    assert!(!h.state.is_dirty());
}

#[test]
fn the_figure_follows_the_values() {
    let folder = folder("values");
    let mut h = open(&folder);
    assert_eq!(running(&h), "stand");
    fill(&mut h, Role::SpinButton, "speed value", "1");
    h.wait(0.5);
    assert_eq!(running(&h), "go");
    // Trying is not a change.
    assert!(!h.state.is_dirty());
    h.click(Role::Button, "Pause Figure");
    let changes = h.state.trial().view.changes;
    h.wait(0.2);
    assert_eq!(h.state.trial().view.changes, changes);
}

#[test]
fn moving_states_is_one_step() {
    let folder = folder("move");
    let mut h = open(&folder);
    let at = state(&h, "go");
    h.drag(at, at + vec2(80.0, 40.0));
    let moved = h.state.graph().machines[0].states[1].at.unwrap();
    assert!(moved[0] > 320.0 && moved[1] > 0.0, "{moved:?}");
    assert_eq!(moved.map(|v| v % 8.0), [0.0, 0.0]);
    assert_eq!(h.state.undo_label(), Some("Move"));
    // The figure goes on: nothing about it changed.
    assert_eq!(h.state.trial().problem, None);
    h.state.command("undo");
    h.settle();
    assert_eq!(h.state.graph().machines[0].states[1].at, Some([320.0, 0.0]));
    assert!(!h.state.is_dirty());
    h.state.command("redo");
    assert_eq!(h.state.graph().machines[0].states[1].at, Some(moved));
}

#[test]
fn a_transition_is_drawn_and_given_a_reason() {
    let folder = folder("transition");
    let mut h = open(&folder);
    let (from, to) = (port(&h, "go"), state(&h, "stand"));
    h.drag(from, to);
    let made = &h.state.graph().machines[0].transitions[1];
    assert_eq!(
        (made.from.as_deref(), made.to.as_str()),
        (Some("go"), "stand")
    );
    assert_eq!(*h.state.chosen(), Chosen::Transition(1));

    h.click(Role::Button, "Add Condition");
    choose(&mut h, "Test", "is below");
    fill(&mut h, Role::SpinButton, "Value", "0.25");
    let made = &h.state.graph().machines[0].transitions[1];
    assert_eq!(made.exit_time, None, "the condition is the reason now");
    assert_eq!(made.when[0].op, CompareOp::Less);
    assert_eq!(made.when[0].value, 0.25);
    assert_eq!(h.state.trial().problem, None);

    // There and back again.
    fill(&mut h, Role::SpinButton, "speed value", "1");
    h.wait(0.5);
    assert_eq!(running(&h), "go");
    fill(&mut h, Role::SpinButton, "speed value", "0");
    h.wait(0.5);
    assert_eq!(running(&h), "stand");

    // From anywhere, for which the trigger is the best reason.
    h.click(Role::Button, "State go");
    h.state.command("from_any");
    h.settle();
    let made = &h.state.graph().machines[0].transitions[2];
    assert_eq!((made.from.as_deref(), made.to.as_str()), (None, "go"));
    assert_eq!(h.state.trial().problem, None);
    // Between the two limits, so that only the trigger counts.
    fill(&mut h, Role::SpinButton, "speed value", "0.4");
    h.click(Role::Button, "Set Off hit");
    h.wait(0.1);
    assert_eq!(running(&h), "go");

    h.state.command("delete");
    h.state.command("undo");
    h.state.command("undo");
    h.settle();
    h.click(Role::Button, "Transition go to stand");
    h.state.command("delete");
    h.settle();
    assert_eq!(h.state.graph().machines[0].transitions.len(), 1);
    assert_eq!(*h.state.chosen(), Chosen::Graph);
}

#[test]
fn a_new_name_reaches_every_use() {
    let folder = folder("rename");
    let mut h = open(&folder);
    h.click(Role::Button, "Parameter speed");
    fill(&mut h, Role::TextInput, "Name", "pace");
    let graph = h.state.graph();
    assert_eq!(graph.parameters[0].name, "pace");
    assert_eq!(graph.machines[0].transitions[0].when[0].param, "pace");
    assert_eq!(*h.state.chosen(), Chosen::Parameter("pace".into()));
    assert_eq!(h.state.trial().problem, None);

    h.click(Role::Button, "State go");
    fill(&mut h, Role::TextInput, "Name", "stand");
    assert_eq!(h.state.graph().machines[0].states[1].name, "go");
    assert!(h.tree_text().contains("already"), "{}", h.tree_text());
}

#[test]
fn what_is_needed_cannot_be_deleted() {
    let folder = folder("delete");
    let mut h = open(&folder);
    h.click(Role::Button, "Clip walk");
    h.state.command("delete");
    h.settle();
    assert_eq!(h.state.graph().clips.len(), 2);
    assert!(
        h.tree_text().contains("needs the clip"),
        "{}",
        h.tree_text()
    );

    // Both states cannot go, so neither does.
    h.state.command("select_all");
    h.state.command("delete");
    h.settle();
    assert_eq!(h.state.graph().machines[0].states.len(), 2);
    h.click(Role::Button, "State stand");
    h.state.command("delete");
    h.settle();
    let machine = &h.state.graph().machines[0];
    assert_eq!((machine.states.len(), machine.entry.as_str()), (1, "go"));
    assert_eq!(machine.transitions.len(), 0);
    assert_eq!(h.state.trial().problem, None);
    h.state.command("undo");
    assert!(!h.state.is_dirty());
}

#[test]
fn states_are_caught_copied_and_arranged() {
    let folder = folder("many");
    let mut h = open(&folder);
    let (a, b) = (state(&h, "stand"), state(&h, "go"));
    h.drag(a - vec2(110.0, 60.0), b + vec2(110.0, 60.0));
    let both = ["go", "stand"].map(str::to_owned);
    assert_eq!(*h.state.chosen(), Chosen::States(both.into()));
    h.state.command("duplicate");
    h.settle();
    let names: Vec<&str> = (h.state.graph().machines[0].states.iter())
        .map(|state| state.name.as_str())
        .collect();
    assert_eq!(names, ["stand", "go", "go 2", "stand 2"]);
    h.state.command("arrange");
    h.settle();
    let states = &h.state.graph().machines[0].states;
    for (index, state) in states.iter().enumerate() {
        let [x, y] = state.at.unwrap();
        for other in &states[index + 1..] {
            let [ox, oy] = other.at.unwrap();
            let apart = (x - ox).abs() >= 168.0 || (y - oy).abs() >= 48.0;
            assert!(apart, "{} lies on {}", state.name, other.name);
        }
    }
    assert_eq!(h.state.trial().problem, None);
}

#[test]
fn a_blend_space_is_made_and_played() {
    let folder = folder("space");
    let mut h = open(&folder);
    h.click(Role::Button, "Add Blend Space");
    // Without clips it cannot work yet, and the figure goes on as before.
    assert!(h.state.trial().problem.is_some());
    assert_eq!(running(&h), "stand");
    h.click(Role::Button, "Add Clip");
    assert!(h.try_find(Role::Button, "One From Another File").is_some());
    h.key(Key::Escape);
    for _ in 0..2 {
        h.click(Role::Button, "Add Clip to Blend");
    }
    let space = h.state.graph().blend_spaces[0].clone();
    let clips: Vec<(&str, f64)> = (space.samples.iter())
        .map(|sample| (sample.clip.as_str(), sample.at[0]))
        .collect();
    assert_eq!(clips, [("idle", 0.0), ("walk", 1.0)]);
    assert_eq!(h.state.trial().problem, None);

    // Clips are dragged in the map in one step.
    let walk = h.find(Role::Slider, "walk in the map").rect.center();
    h.drag(walk, walk - vec2(60.0, 0.0));
    let now = h.state.graph().blend_spaces[0].samples[1].at[0];
    assert!(now > 0.1 && now < 0.95, "{now}");
    h.state.command("undo");
    h.settle();
    assert_eq!(h.state.graph().blend_spaces[0], space);

    h.click(Role::Button, "State stand");
    choose(&mut h, "Plays a", "Blend space");
    let motion = &h.state.graph().machines[0].states[0].motion;
    assert_eq!(*motion, MotionDef::BlendSpace(space.name));
    assert_eq!(h.state.trial().problem, None);
}

#[test]
fn a_machine_in_a_state_opens_by_double_click() {
    let folder = folder("machine");
    let mut h = open(&folder);
    h.click(Role::Button, "Add Machine");
    assert!(
        h.try_find(Role::Button, "State start").is_some(),
        "{}",
        h.tree_text()
    );
    h.click(Role::Button, "Machine body");
    h.click(Role::Button, "State stand");
    choose(&mut h, "Plays a", "Machine");
    assert_eq!(h.state.trial().problem, None);
    let at = state(&h, "stand");
    h.double_click_at(at);
    h.settle();
    assert!(
        h.try_find(Role::Button, "State start").is_some(),
        "{}",
        h.tree_text()
    );
}

#[test]
fn saving_keeps_everything_and_notices_others() {
    let folder = folder("save");
    let mut h = open(&folder);
    h.click(Role::Button, "State go");
    fill(&mut h, Role::SpinButton, "Speed", "1.5");
    assert!(h.state.is_dirty());
    h.state.save().unwrap();
    assert!(!h.state.is_dirty());
    let file = folder.0.join(PATH);
    let text = fs::read_to_string(&file).unwrap();
    assert_eq!(GraphDef::from_json(&text).unwrap(), *h.state.graph());

    let mut other = h.state.graph().clone();
    other.machines[0].states[1].speed = 3.0;
    fs::write(&file, other.to_json().unwrap()).unwrap();
    h.wait(2.0);
    h.click(Role::Button, "Read Again");
    assert_eq!(h.state.graph().machines[0].states[1].speed, 3.0);
    assert!(!h.state.is_dirty());
    h.state.command("undo");
    assert_eq!(h.state.graph().machines[0].states[1].speed, 1.5);
}

#[test]
fn a_problem_says_where_it_is_and_goes_away() {
    let folder = folder("problem");
    let mut h = open(&folder);
    h.click(Role::Button, "Clip walk");
    fill(&mut h, Role::SpinButton, "At second", "0.2");
    choose(&mut h, "In the file", "idle");
    assert_eq!(h.state.trial().problem, None, "the same clip twice is fine");
    h.click(Role::Button, "Graph Figure");
    h.click(Role::Button, "Add Foot");
    h.click(Role::Button, "Add Foot");
    let problem = h.state.trial().problem.clone().expect("hips are no foot");
    let shown = h.nodes().iter().any(|node| {
        let text = node.value.as_ref().unwrap_or(&node.name);
        *text == problem
    });
    assert!(shown, "{problem}\n{}", h.tree_text());
    h.state.command("undo");
    h.state.command("undo");
    h.settle();
    assert_eq!(h.state.trial().problem, None);
}

#[test]
fn strands_swing_by_themselves() {
    let folder = folder("strands");
    let mut h = open(&folder);
    h.click(Role::Button, "Graph Figure");
    h.click(Role::Button, "Add Strand");
    h.settle();
    assert_eq!(h.state.trial().problem, None);
    let made = h.state.graph().dangle.clone();
    assert_eq!(made, [DangleDef::new(&made[0].joint)]);
    assert!(!made[0].joint.is_empty(), "one of the figure is taken");
    for (name, value) in [
        ("Swings per second", "3"),
        ("Damping", "0.5"),
        ("Gravity", "0.25"),
        ("Air", "2"),
        ("Radius", "0.1"),
    ] {
        fill(&mut h, Role::SpinButton, name, value);
        h.settle();
    }
    let strand = h.state.graph().dangle[0].clone();
    assert_eq!(
        (strand.hertz, strand.damping, strand.gravity),
        (3.0, 0.5, 0.25)
    );
    assert_eq!((strand.air, strand.radius), (2.0, 0.1));
    assert_eq!(h.state.trial().problem, None);
    // It is in the file, and one step for each change.
    h.state.save().unwrap();
    let saved = fs::read_to_string(folder.0.join(PATH)).unwrap();
    assert_eq!(GraphDef::from_json(&saved).unwrap().dangle, [strand]);
    for _ in 0..6 {
        h.state.command("undo");
    }
    h.settle();
    assert_eq!(h.state.graph().dangle, []);
    h.state.command("redo");
    h.settle();
    h.click(Role::Button, "Remove Strand 1");
    h.settle();
    assert_eq!(h.state.graph().dangle, []);
}

/// What the figure plays, and how many seconds into it.
fn playing(h: &Screen) -> (String, f64) {
    let now = h.state.trial().playing("body");
    let (clip, time) = now.expect("a state plays something");
    (clip.to_owned(), time)
}

/// How far the slider of a parameter goes.
fn reach(h: &Screen, name: &str) -> [Option<f64>; 2] {
    let slider = h.find(Role::Slider, name).raw;
    [slider.min_numeric_value(), slider.max_numeric_value()]
}

/// The matrices of all joints a moment after the graph began.
fn soon(h: &mut Screen) -> Vec<[[f32; 4]; 3]> {
    h.click(Role::Button, "Start Over");
    h.wait(0.2);
    h.state.trial().pose().expect("a figure").joints
}

#[test]
fn a_search_is_made_and_finds_clips() {
    let folder = folder("search");
    let mut h = open(&folder);
    // High enough for all lists.
    h.resize([1280.0, 1800.0]);
    h.click(Role::Button, "Add Search");
    h.settle();
    let made = h.state.graph().clone();
    let search = made.searches[0].clone();
    assert_eq!(*h.state.chosen(), Chosen::Search(search.name.clone()));
    assert_eq!(search.velocity, ["x", "z"]);
    assert_eq!(search.clips, ["idle", "walk"]);
    // All that it needs came with it, in one step.
    assert_eq!(h.state.trial().problem, None);
    assert_eq!(made.root_motion.as_ref().unwrap().joint, "hips");
    assert_eq!(made.parameters.len(), 4);
    h.state.command("undo");
    h.settle();
    assert!(!h.state.is_dirty());
    h.state.command("redo");
    h.settle();
    h.click(Role::Button, "Search search");
    assert!(h.unnamed_controls().is_empty());

    // It has as much room as people need to go anywhere.
    assert_eq!(reach(&h, "z"), [Some(-4.0), Some(4.0)]);
    h.click(Role::Button, "Add Parameter");
    fill(&mut h, Role::TextInput, "Name", "turn");
    h.click(Role::Button, "Search search");
    choose(&mut h, "Turn", "turn");
    let turn = h.state.graph().searches[0].turn.clone();
    assert_eq!(turn.as_deref(), Some("turn"));
    assert_eq!(reach(&h, "turn"), [Some(-180.0), Some(180.0)]);

    for (name, value) in [
        ("Way counts", "2"),
        ("Reacts in", "0.3"),
        ("Looks every", "0.05"),
        ("Blend", "0.4"),
        ("Steers by", "40"),
    ] {
        fill(&mut h, Role::SpinButton, name, value);
        h.settle();
    }
    h.click(Role::Button, "Add Joint");
    choose(&mut h, "Joint", "leg.l");
    h.click(Role::CheckBox, "Mirrored too");
    h.settle();
    let now = h.state.graph().searches[0].clone();
    assert_eq!(
        (now.path, now.half_life, now.every, now.blend, now.steer),
        (2.0, 0.3, 0.05, 0.4, 40.0)
    );
    assert_eq!(
        (now.joints.as_slice(), now.mirrored),
        (&["leg.l".to_owned()][..], true)
    );
    assert_eq!(h.state.trial().problem, None);

    // A state plays it, and what it found is shown.
    h.click(Role::Button, "State stand");
    choose(&mut h, "Plays a", "Search");
    let motion = &h.state.graph().machines[0].states[0].motion;
    assert_eq!(*motion, MotionDef::Search("search".to_owned()));
    assert_eq!(h.state.trial().problem, None);
    h.wait(0.3);
    let (clip, _) = playing(&h);
    assert!(
        h.tree_text().contains(&format!("{clip}, ")),
        "{}",
        h.tree_text()
    );

    // With only one clip left it can find no other one.
    h.click(Role::Button, "Search search");
    h.settle();
    picture(&h, "search");
    h.click(Role::CheckBox, "idle");
    h.click(Role::CheckBox, "Mirrored too");
    h.settle();
    assert_eq!(h.state.graph().searches[0].clips, ["walk"]);
    h.wait(0.3);
    assert_eq!(playing(&h).0, "walk");
    // Now it needs the clip, and the state needs it.
    h.click(Role::Button, "Clip walk");
    h.state.command("delete");
    h.settle();
    assert_eq!(h.state.graph().clips.len(), 2);
    h.click(Role::Button, "Search search");
    fill(&mut h, Role::TextInput, "Name", "on foot");
    assert_eq!(*h.state.chosen(), Chosen::Search("on foot".to_owned()));
    let motion = &h.state.graph().machines[0].states[0].motion;
    assert_eq!(*motion, MotionDef::Search("on foot".to_owned()));
    h.state.command("delete");
    h.settle();
    assert_eq!(h.state.graph().searches.len(), 1, "a state plays it");
    h.state.save().unwrap();
    let saved = fs::read_to_string(folder.0.join(PATH)).unwrap();
    assert_eq!(GraphDef::from_json(&saved).unwrap(), *h.state.graph());
}

#[test]
fn a_stretch_of_a_clip_ends_where_a_script_says() {
    let folder = folder("warps");
    let mut h = open(&folder);
    // High enough for all lists.
    h.resize([1280.0, 1800.0]);
    h.click(Role::Button, "Clip walk");
    let length = h.state.trial().rig().unwrap().clip_length("walk").unwrap();
    // It says what is missing, instead of making something that cannot work.
    assert!(h.try_find(Role::Button, "Add Stretch").is_none());
    h.click(Role::CheckBox, "Repeats");
    assert!(h.try_find(Role::Button, "Add Stretch").is_none());
    h.click(Role::Button, "Graph Figure");
    h.click(Role::CheckBox, "Clips move it");
    h.click(Role::Button, "Clip walk");
    h.click(Role::Button, "Add Stretch");
    h.settle();
    let all = WarpDef {
        name: "place".to_owned(),
        clip: "walk".to_owned(),
        from: 0.0,
        to: length,
        joint: None,
    };
    assert_eq!(h.state.graph().warps, [all]);
    assert_eq!(h.state.trial().problem, None);
    assert!(h.try_find(Role::Button, "Add Stretch").is_none(), "no room");

    // One end, then all of it, each in one step.
    let name = format!("place to {length} s");
    let end = h.find(Role::Slider, &name).rect.center();
    let bar = h.find(Role::Group, "Stretches in the clip").rect;
    let half = vec2(bar.width() / 2.0, 0.0);
    h.drag(end, end - half);
    let one = h.state.graph().warps[0].clone();
    assert!((one.to - length / 2.0).abs() < length * 0.05, "{one:?}");
    let middle = pos2(bar.left() + bar.width() * 0.25, end.y);
    h.drag(middle, middle + half / 2.0);
    let moved = h.state.graph().warps[0].clone();
    assert!(
        (moved.from - length / 4.0).abs() < length * 0.05,
        "{moved:?}"
    );
    let long = |warp: &WarpDef| warp.to - warp.from;
    assert!((long(&moved) - long(&one)).abs() < 2e-3, "{moved:?}");
    h.state.command("undo");
    h.settle();
    assert_eq!(h.state.graph().warps, std::slice::from_ref(&one));

    // A second one begins where that ends, and is not pulled over it.
    h.click(Role::Button, "Add Stretch");
    h.settle();
    let two = h.state.graph().warps[1].clone();
    assert_eq!([two.from, two.to], [one.to, length]);
    let start = pos2(bar.left() + bar.width() * 0.52, end.y);
    h.drag(start, start - half);
    assert_eq!(h.state.graph().warps[1].from, one.to);
    picture(&h, "warps");
    assert_eq!(h.state.trial().problem, None);
    h.click(Role::Button, "Remove Stretch 2");
    h.settle();
    choose(&mut h, "What arrives", "arm.r");
    // The clip and its event have names too, above this one.
    let names = h.nodes();
    let names = names
        .iter()
        .filter(|n| n.role == Role::TextInput && n.name == "Name");
    let name = names
        .map(|n| n.rect.center())
        .max_by(|a, b| a.y.total_cmp(&b.y));
    h.double_click_at(name.unwrap());
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text("ledge");
    h.key(Key::Enter);
    fill(&mut h, Role::SpinButton, "From", "0.1");
    let warp = &h.state.graph().warps[0];
    assert_eq!(warp.name, "ledge");
    assert_eq!(warp.joint.as_deref(), Some("arm.r"));
    assert_eq!(warp.from, 0.1);
    assert_eq!(h.state.trial().problem, None);
    // It goes along with its clip.
    let kept = h.state.graph().clone();
    h.state.save().unwrap();
    let saved = fs::read_to_string(folder.0.join(PATH)).unwrap();
    assert_eq!(GraphDef::from_json(&saved).unwrap(), kept);
}

#[test]
fn a_clip_is_mirrored_at_once() {
    let folder = folder("mirror");
    let mut h = open(&folder);
    // High enough for all lists.
    h.resize([1280.0, 1800.0]);
    h.click(Role::Button, "Graph Figure");
    let pair = h.try_find(Role::Button, "Add Pair");
    assert!(pair.is_none(), "nothing asks for it");
    // It walks from the beginning.
    h.click(Role::Button, "State go");
    h.state.command("start_here");
    h.click(Role::Button, "Clip walk");
    let before = soon(&mut h);
    h.click(Role::CheckBox, "Mirrored");
    h.settle();
    assert!(h.state.graph().clips[1].mirror);
    assert_eq!(h.state.trial().problem, None);
    let after = soon(&mut h);
    // What the left arm did is now done by the right one, in a mirror.
    // They are in the order of the skin in the file.
    let joints = ["hips", "chest", "head", "arm.l", "arm.r", "leg.l", "leg.r"];
    let other = [0, 1, 2, 4, 3, 6, 5];
    let mut apart = 0.0_f32;
    for joint in 0..joints.len() {
        for row in 0..3 {
            for column in 0..4 {
                let turned = (row == 0) != (column == 0);
                let sign = if turned { -1.0 } else { 1.0 };
                let seen = before[other[joint]][row][column] * sign;
                let now = after[joint][row][column];
                assert!((seen - now).abs() < 1e-3, "{}: {seen} {now}", joints[joint]);
                apart = apart.max((now - before[joint][row][column]).abs());
            }
        }
    }
    assert!(apart > 0.05, "it walks as before");

    // Joints whose names do not say it are paired by hand.
    h.click(Role::Button, "Graph Figure");
    h.click(Role::Button, "Add Pair");
    h.settle();
    assert_eq!(h.state.trial().problem, None);
    choose(&mut h, "One side", "arm.l");
    choose(&mut h, "Other side", "arm.r");
    let sides = &h.state.graph().sides;
    assert_eq!(sides.get("arm.l").map(String::as_str), Some("arm.r"));
    assert_eq!((sides.len(), &h.state.trial().problem), (1, &None));
    picture(&h, "sides");
    h.click(Role::Button, "Remove Pair 1");
    h.settle();
    assert!(h.state.graph().sides.is_empty());
}

#[test]
fn a_name_that_is_being_typed_stays_with_its_owner() {
    let folder = folder("typing");
    let mut h = open(&folder);
    h.click(Role::Button, "Parameter speed");
    h.settle();
    let name = h.find(Role::TextInput, "Name").rect.center();
    h.double_click_at(name);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text("pace");
    h.click(Role::Button, "Parameter hit");
    h.settle();
    let parameters = &h.state.graph().parameters;
    let names: Vec<_> = parameters.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["pace", "hit"]);
    assert_eq!(*h.state.chosen(), Chosen::Parameter("hit".to_owned()));
}

/// Writes the window to a folder, for people to look at.
fn picture(h: &Screen, name: &str) {
    if let Some(folder) = std::env::var_os("GRAPH_SCREEN_PICTURES") {
        let path = PathBuf::from(folder).join(format!("{name}.png"));
        fs::write(path, h.image().encode_png().unwrap()).unwrap();
    }
}

#[test]
fn little_room_is_enough() {
    let folder = folder("narrow");
    let mut h = open(&folder);
    for (width, least) in [(1000.0, 480.0), (800.0, 480.0), (640.0, 320.0)] {
        h.resize([width, 760.0]);
        h.state.command("frame");
        h.wait(0.3);
        picture(&h, &format!("graph-{width}"));
        let canvas = h.find(Role::Canvas, "Machine body").rect;
        assert!(canvas.width() >= least, "{width}: {canvas}");
        assert!(canvas.right() <= width, "{width}: {canvas}");
        for name in ["Clip walk", "Parameter speed", "Layer base"] {
            h.click(Role::Button, name);
            assert!(h.unnamed_controls().is_empty(), "{width}: {name}");
        }
        h.click(Role::Button, "State go");
        assert_eq!(h.state.chosen(), &Chosen::States(["go".to_owned()].into()));
    }
    assert!(!h.state.is_dirty(), "looking changes nothing");
}

/// Nothing is drawn for a person who works in another window.
#[test]
fn the_figure_stands_still_while_nobody_works_in_studio() {
    let folder = folder("rest");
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
