//! The mind editor, used through mouse and keyboard only.

use std::fs;
use std::path::PathBuf;

use mind_screen::{Available, MindScreen, READY_MADE, Watch};
use minds::{Again, Does, Goal, MindDef, NodeDef, Shown, Test};
use studio_ui::accesskit::Role;
use studio_ui::harness::Harness;
use studio_ui::{Key, Modifiers, vec2};

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const PATH: &str = "minds/guard.bsmind";

fn folder(name: &str) -> Folder {
    let id = std::process::id();
    let to = std::env::temp_dir().join(format!("forge-mind-screen-{name}-{id}"));
    let _ = fs::remove_dir_all(&to);
    fs::create_dir_all(to.join("minds")).unwrap();
    mind_screen::create(&to, PATH).unwrap();
    Folder(to.canonicalize().unwrap())
}

struct State {
    screen: MindScreen,
    characters: Vec<String>,
    watch: Option<Watch>,
}

type Screen = Harness<State>;

fn open(folder: &Folder) -> Screen {
    let state = State {
        screen: MindScreen::open(&folder.0, PATH).unwrap(),
        characters: Vec::new(),
        watch: None,
    };
    let texts = |all: &[&str]| -> Vec<String> { all.iter().map(|one| (*one).into()).collect() };
    let minds = texts(&[PATH, "shared/flee away.bsmind"]);
    let (clips, sounds) = (texts(&["Wave", "Punch"]), texts(&["growl"]));
    let tasks = texts(&["strike", "reload"]);
    let mut h = Harness::new([1280.0, 1100.0], state, move |ui, state| {
        let available = Available {
            minds: &minds,
            clips: &clips,
            sounds: &sounds,
            tasks: &tasks,
        };
        state.screen.watch(state.watch.clone());
        state.screen.show(ui, available, &state.characters);
    });
    h.settle();
    h
}

fn fill(h: &mut Screen, role: Role, name: &str, value: &str) {
    let at = h.find(role, name).rect.center();
    h.double_click_at(at);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text(value);
    h.key(Key::Enter);
}

fn mind(h: &Screen) -> &MindDef {
    h.state.screen.mind()
}

/// The nodes that people see under a title.
fn titles(node: &NodeDef) -> Vec<String> {
    node.children().iter().map(NodeDef::title).collect()
}

fn add(h: &mut Screen, kind: &str) {
    h.click(Role::Button, "Add");
    h.click(Role::Button, kind);
}

fn row(h: &mut Screen, title: &str) {
    h.click(Role::TreeItem, title);
}

#[test]
fn a_mind_is_built_from_nothing() {
    let folder = folder("build");
    let mut h = open(&folder);
    assert!(
        h.unnamed_controls().is_empty(),
        "{:?}",
        h.unnamed_controls()
    );
    // The first thing goes below the root, and the next one after that.
    add(&mut h, "Go");
    add(&mut h, "Wait");
    let all: Vec<&str> = (mind(&h).root.children().iter())
        .map(|child| child.does.word())
        .collect();
    assert_eq!(all, ["go", "wait"], "{}", h.tree_text());

    // The one that was added last is chosen, and its values show.
    fill(&mut h, Role::SpinButton, "Seconds", "3");
    let Does::Wait { seconds, .. } = mind(&h).root.children()[1].does else {
        panic!("it waits");
    };
    assert_eq!(seconds, 3.0);
    let go = mind(&h).root.children()[0].clone();
    row(&mut h, &go.title());
    assert_eq!(h.state.screen.chosen(), [go.id]);
    fill(&mut h, Role::TextInput, "To", "home");
    fill(&mut h, Role::SpinButton, "Speed", "2.5");
    h.click(Role::Button, "Add Test");
    fill(&mut h, Role::TextInput, "Test", "health < 20");
    let go = &mind(&h).root.children()[0];
    let Does::Go { to, speed, .. } = &go.does else {
        panic!("it goes");
    };
    assert_eq!((to, *speed), (&Goal::Key("home".into()), Some(2.5)));
    assert_eq!(go.when, [Test::parse("health < 20").unwrap()]);

    // What cannot be is refused and said, and nothing changes.
    fill(&mut h, Role::TextInput, "Test", "health <");
    assert!(h.state.screen.problem().is_some());
    assert_eq!(
        mind(&h).root.children()[0].when,
        [Test::parse("health < 20").unwrap()]
    );

    assert!(h.state.screen.is_dirty());
    h.state.screen.save().unwrap();
    assert!(!h.state.screen.is_dirty());
    let text = fs::read_to_string(folder.0.join(PATH)).unwrap();
    assert_eq!(
        MindDef::from_json(&text).unwrap().to_json(),
        mind(&h).to_json()
    );
    while h.state.screen.undo_label().is_some() {
        h.state.screen.command("undo");
        h.frame();
    }
    assert!(mind(&h).root.children().is_empty());
    let again = mind_screen::create(&folder.0, PATH);
    assert!(again.unwrap_err().contains("already there"));
}

#[test]
fn it_starts_from_a_ready_made_mind_and_every_node_shows() {
    let folder = folder("ready");
    let mut h = open(&folder);
    for (name, _, text) in READY_MADE {
        h.click(Role::Button, name);
        let wanted = MindDef::from_json(text).unwrap();
        assert_eq!(mind(&h).to_json(), wanted.to_json(), "{name}");
        let mut ids = Vec::new();
        mind(&h).root.walk(&mut |node| ids.push(node.id));
        for id in ids {
            h.state.screen.choose(vec![id]);
            h.settle();
            let title = mind(&h).get(id).unwrap().title();
            assert!(h.try_find(Role::TreeItem, &title).is_some(), "{title}");
            let unnamed = h.unnamed_controls();
            assert!(unnamed.is_empty(), "{name}, {title}: {unnamed:?}");
        }
    }
    assert_eq!(h.state.screen.problem(), None);
    // Each is one step.
    let mut steps = 0;
    while h.state.screen.undo_label().is_some() {
        h.state.screen.command("undo");
        steps += 1;
    }
    assert_eq!(steps, READY_MADE.len());
}

#[test]
fn nodes_are_moved_wrapped_copied_and_taken_away() {
    let folder = folder("move");
    let mut h = open(&folder);
    h.click(Role::Button, "Guard");
    let start = titles(&mind(&h).root);
    assert_eq!(
        start,
        ["Strike", "Chase", "Search", "Go to a noise", "Patrol"]
    );
    let (from, onto) = (
        h.find(Role::TreeItem, "Patrol").rect,
        h.find(Role::TreeItem, "Chase").rect,
    );
    h.drag(
        from.left_center() + vec2(70.0, 0.0),
        onto.left_top() + vec2(30.0, 3.0),
    );
    let now = titles(&mind(&h).root);
    assert_eq!(now[1], "Patrol", "{now:?}");

    row(&mut h, "Chase");
    h.key_with(Modifiers::CTRL, Key::D);
    let now = titles(&mind(&h).root);
    assert_eq!(now.iter().filter(|title| *title == "Chase").count(), 2);
    h.key(Key::Delete);
    assert_eq!(titles(&mind(&h).root).len(), 5);

    let ids: Vec<u32> = mind(&h).root.children()[..2].iter().map(|n| n.id).collect();
    row(&mut h, "Strike");
    h.state.screen.choose(ids);
    h.key_with(Modifiers::CTRL, Key::L);
    let new = &mind(&h).root.children()[0];
    assert_eq!(new.does.word(), "all");
    assert_eq!(titles(new), ["Strike", "Patrol"]);

    // Up to what it is below, and the copy goes into another place.
    row(&mut h, "Chase");
    let ctrl_shift = Modifiers::CTRL | Modifiers::SHIFT;
    h.key_with(ctrl_shift, Key::C);
    row(&mut h, "Strike");
    h.key_with(ctrl_shift, Key::V);
    let new = &mind(&h).root.children()[0];
    assert_eq!(titles(new), ["Strike", "Chase", "Patrol"]);
    let new = new.id;
    h.key(Key::U);
    assert_eq!(h.state.screen.chosen(), [new]);
}

#[test]
fn what_the_game_has_can_be_picked() {
    let folder = folder("pick");
    let mut h = open(&folder);
    for (kind, row, option) in [
        ("Play a Clip", "Clip", "Punch"),
        ("Play a Sound", "Sound", "growl"),
        ("Task of the Script", "Function", "reload"),
    ] {
        add(&mut h, kind);
        h.click(Role::ComboBox, row);
        h.click(Role::ListBoxOption, option);
    }
    add(&mut h, "Another Mind");
    h.click(Role::ComboBox, "File");
    h.type_text("flee");
    h.key(Key::Enter);
    let all: Vec<&Does> = (mind(&h).root.children().iter())
        .map(|child| &child.does)
        .collect();
    assert!(matches!(all[0], Does::Play { clip, .. } if clip == "Punch"));
    assert!(matches!(all[1], Does::Sound { sound } if sound == "growl"));
    assert!(matches!(all[2], Does::Task { task, .. } if task == "reload"));
    // By its place from the folder of this one.
    let Does::Mind { file } = all[3] else {
        panic!("another mind");
    };
    assert_eq!(file, "../shared/flee%20away.bsmind");
    assert_eq!(h.state.screen.problem(), None);
}

#[test]
fn how_often_and_how_well_is_set() {
    let folder = folder("values");
    let mut h = open(&folder);
    add(&mut h, "The Best One");
    add(&mut h, "Wait");
    h.click(Role::Button, "Add Score");
    fill(&mut h, Role::TextInput, "By", "health");
    fill(&mut h, Role::SpinButton, "Good at", "80");
    fill(&mut h, Role::SpinButton, "Chance", "50");
    h.click(Role::ComboBox, "Is done");
    h.click(Role::ListBoxOption, "Several times");
    let best = &mind(&h).root.children()[0];
    let Does::Best { scores, .. } = &best.does else {
        panic!("it chooses the best");
    };
    let score = &scores[0][0];
    assert_eq!((score.of.to_string().as_str(), score.to), ("health", 80.0));
    let wait = &best.children()[0];
    assert_eq!((wait.chance, wait.again), (0.5, Again::Times(2)));
}

#[test]
fn a_character_of_the_running_game_shows() {
    let folder = folder("watch");
    let mut h = open(&folder);
    h.click(Role::Button, "Shy Animal");
    h.state.screen.save().unwrap();
    let mut ids = Vec::new();
    mind(&h).root.walk(&mut |node| ids.push(node.id));
    let nodes = |running: usize| -> Vec<Shown> {
        let shown = |at| Shown {
            running: at == running,
            last: (at == 2).then_some(false),
            ago: 0.5,
        };
        (0..ids.len()).map(shown).collect()
    };
    h.state.characters = vec!["Deer".into(), "Hare".into()];
    h.state.watch = Some(Watch {
        name: "Deer".into(),
        nodes: nodes(1),
        known: vec![("target".into(), "Wolf".into())],
    });
    h.settle();
    let text = h.tree_text();
    assert!(text.contains("Wolf"), "{text}");
    assert!(h.state.screen.is_running(ids[1]));
    assert!(!h.state.screen.is_running(ids[2]));
    h.click(Role::ComboBox, "Character");
    h.click(Role::ListBoxOption, "Hare");
    assert_eq!(h.state.screen.wanted(), Some("Hare"));

    // The nodes keep their marks while the file is changed, and new ones have none.
    h.state.screen.choose(vec![ids[0]]);
    h.settle();
    add(&mut h, "Wait");
    assert!(h.state.screen.is_running(ids[1]));
    // The game has another file, and then nothing is said about the nodes.
    h.state.watch = Some(Watch {
        name: "Hare".into(),
        nodes: Vec::new(),
        known: Vec::new(),
    });
    h.settle();
    assert!(!h.state.screen.is_running(ids[1]));
    assert!(h.tree_text().contains("another version"));
}
