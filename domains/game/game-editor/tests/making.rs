//! What a level has become, as the commands that make it so.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use foundation::quat::Quat;
use game_editor::commands::making::calls_between;
use game_editor::commands::{Step, call, level_commands};
use game_editor::session::Session;
use live_link::level_document::{Content, LevelDocument, Plant};
use reflect::command::{Call, Loose};

fn forge() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

/// The same turn in a level that is compared: a quaternion of a file is not always exactly 1 long.
fn like(turn: &mut Quat, wanted: Quat) {
    if turn.dot(wanted).abs() > 1.0 - 1e-6 {
        *turn = wanted;
    }
}

/// `level` with turns that are nearly those of `wanted` as they are there.
fn with_turns_of(mut level: LevelDocument, wanted: &LevelDocument) -> LevelDocument {
    for (id, entity) in &mut level.entities {
        let Some(other) = wanted.entities.get(id) else {
            continue;
        };
        like(&mut entity.transform.rotation, other.transform.rotation);
        if let (Content::Instance(copy), Content::Instance(other)) =
            (&mut entity.content, &other.content)
        {
            for (node, change) in &mut copy.overrides {
                let other = other.overrides.get(node).and_then(|other| other.rotation);
                if let (Some(turn), Some(other)) = (&mut change.rotation, other) {
                    like(turn, other);
                }
            }
        }
    }
    for (name, prefab) in &mut level.prefabs {
        for (id, node) in &mut prefab.nodes {
            let other = wanted.prefabs.get(name).and_then(|p| p.nodes.get(id));
            if let Some(other) = other {
                like(&mut node.transform.rotation, other.transform.rotation);
            }
        }
    }
    level
}

/// Builds the levels of a project again, each from nothing with a script.
fn built_again(project: &str) {
    // Nothing is saved, so the example stays as it is.
    let to = forge().join(project);
    let mut count = 0;
    for entry in fs::read_dir(to.join("levels")).unwrap() {
        let file = entry.unwrap().path();
        if file.extension().is_none_or(|ending| ending != "bslevel") {
            continue;
        }
        let wanted = LevelDocument::load_from_path(&file).unwrap();
        let making = calls_between(&LevelDocument::new("New"), &wanted).unwrap();
        assert_eq!(making.missing, Vec::<String>::new(), "{}", file.display());
        let mut script = String::new();
        for call in &making.calls {
            writeln!(script, "{call}").unwrap();
        }
        let new = LevelDocument::new("New");
        let mut session = Session::create(&to.join("levels/again.bslevel"), new).unwrap();
        let inputs = [("text", Loose::Text(script.clone()))];
        let all = level_commands();
        let done = call(
            &all,
            &mut session,
            "script.run",
            &inputs.into(),
            Step::default(),
        );
        if let Err(problem) = done {
            let line = problem.to_string();
            let line = line.split("script.luau:").nth(1).unwrap_or_default();
            let digits = line.chars().take_while(char::is_ascii_digit);
            let line = digits.collect::<String>().parse::<usize>().unwrap_or(1);
            let text: String = script.lines().nth(line - 1).unwrap_or_default().into();
            panic!("{}: {problem}\n{text:.900}", file.display());
        }
        let again = with_turns_of(session.editor.level().clone(), &wanted);
        let texts = [&again, &wanted].map(|level| level.to_text().unwrap());
        let mut lines = texts[0].lines().zip(texts[1].lines());
        if let Some((is, was)) = lines.find(|(is, was)| is != was) {
            panic!("{}: {is:.300}\ninstead of {was:.300}", file.display());
        }
        assert!(again == wanted, "{}", file.display());
        // Nothing is left to do.
        let rest = calls_between(&again, &wanted).unwrap();
        assert_eq!(rest.calls, []);
        assert!(session.editor.undo());
        assert_eq!(*session.editor.level(), LevelDocument::new("New"));
        count += 1;
    }
    assert!(count > 0);
}

#[test]
fn a_script_builds_the_levels_of_the_foundry_again() {
    built_again("domains/game/game-runtime/examples/foundry");
}

#[test]
fn a_script_builds_night_watch_again_with_its_ground() {
    built_again("domains/game/game-runtime/examples/night_watch");
}

#[test]
fn a_script_builds_the_skid_yard_and_the_key_and_the_door_again() {
    built_again("domains/game/game-runtime/examples/skid_yard");
    built_again("platform/game-script/examples/key_and_door");
}

/// Models have other usual values than blades of grass, and may still have those of grass.
#[test]
fn plants_with_a_model_keep_what_is_usual_for_grass() {
    let file = forge().join("domains/game/game-runtime/examples/night_watch/levels/yard.bslevel");
    let with = |plants: Vec<Plant>| {
        let mut level = LevelDocument::load_from_path(&file).unwrap();
        level.terrain.as_mut().unwrap().plants = plants;
        level
    };
    let grass = Plant::blades("Things");
    let things = Plant {
        model: Some("pebbles".into()),
        ..grass.clone()
    };
    let wanted = with(vec![things]);
    for before in [with(Vec::new()), with(vec![grass])] {
        let making = calls_between(&before, &wanted).unwrap();
        assert_eq!(making.calls.len(), 1, "{:?}", making.calls);
        let to = file.with_file_name("again.bslevel");
        let mut session = Session::create(&to, before).unwrap();
        let Call { name, inputs } = &making.calls[0];
        call(
            &level_commands(),
            &mut session,
            name,
            inputs,
            Step::default(),
        )
        .unwrap();
        let ground = |level: &LevelDocument| level.terrain.clone().unwrap().plants;
        assert_eq!(ground(session.editor.level()), ground(&wanted));
    }
}

/// Everything that can be different about objects, as a step that no command made.
#[test]
fn what_somebody_has_changed_is_done_again_by_commands() {
    let folder = forge().join("domains/game/game-runtime/examples/foundry/levels");
    let level = LevelDocument::load_from_path(&folder.join("day.bslevel")).unwrap();
    let open = |level: &LevelDocument| {
        Session::create(&folder.join("changed.bslevel"), level.clone()).unwrap()
    };
    let mut session = open(&level);
    let all = level_commands();
    let run = |session: &mut Session, name: &str, inputs: Loose| {
        let done = call(&all, session, name, &inputs, Step::default());
        done.unwrap_or_else(|problem| panic!("{name}: {problem}"))
    };
    let own = |id: &&u64| {
        let entity = &level.entities[id];
        matches!(entity.content, Content::Own(_)) && entity.parent.is_none()
    };
    let plain = level.entities.keys().filter(own);
    let ids: Vec<f64> = plain.take(6).map(|&id| id as f64).collect();
    let mut copies = level.entities.iter();
    let copy = copies.find(|(_, entity)| matches!(entity.content, Content::Instance(_)));
    let copy = *copy.unwrap().0 as f64;
    let one = |id: f64| Loose::List(vec![id.into()]);
    let steps = [
        (
            "object.rename",
            [("id", ids[0].into()), ("name", "Other".into())].into(),
        ),
        (
            "object.place",
            [
                ("ids", one(ids[1])),
                ("by", [1.5, 0.25, -3.1].into()),
                ("turn", [12.3, 45.6, 7.8].into()),
            ]
            .into(),
        ),
        (
            "object.set_parent",
            [("ids", one(ids[2])), ("parent", ids[1].into())].into(),
        ),
        ("object.duplicate", [("ids", one(ids[1]))].into()),
        ("object.remove", [("ids", one(ids[3]))].into()),
        (
            "object.add_part",
            [("ids", one(ids[4])), ("part", "light".into())].into(),
        ),
        (
            "object.change",
            [
                ("ids", one(copy)),
                ("tags", Loose::List(vec!["mine".into()])),
            ]
            .into(),
        ),
        (
            "prefab.make",
            [("id", ids[5].into()), ("name", "made".into())].into(),
        ),
        (
            "world.change",
            [("gravity", [0.0, -1.6, 0.0].into())].into(),
        ),
    ];
    for (name, inputs) in steps {
        run(&mut session, name, inputs);
        let after = session.editor.level().clone();
        let making = calls_between(&level, &after).unwrap();
        let mut again = open(&level);
        for call in &making.calls {
            run(&mut again, &call.name, call.inputs.clone());
        }
        if name == "prefab.make" {
            // It is told as what it is, which no command puts in the place of an object.
            assert_eq!(making.missing.len(), 1, "{:?}", making.missing);
            return;
        }
        assert_eq!(making.missing, Vec::<String>::new(), "{name}");
        let again = with_turns_of(again.editor.level().clone(), &after);
        assert_eq!(again.to_text().unwrap(), after.to_text().unwrap(), "{name}");
    }
}
