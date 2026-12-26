//! The checker and the runtime, which has a Luau of its own, in one program: what one of them knows
//! has to be there in the other one.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use game_script::headless::HeadlessGame;
use game_script::{HOOKS, ScriptLimits};
use live_link::level_document::{Asset, AssetKind, Components, Entity, LevelDocument, Script};
use script_check::Checker;

/// What a script prints while a level begins that has nothing but this script.
fn run(source: &str) -> Vec<String> {
    let mut level = LevelDocument::new("test");
    let asset = Asset {
        kind: AssetKind::Script,
        path: "a.luau".to_owned(),
        sha256: "0".repeat(64),
        bytes: source.len() as u64,
    };
    level.assets.insert("a".to_owned(), asset);
    let parts = Components {
        script: Some(Script {
            asset: "a".to_owned(),
            params: BTreeMap::new(),
        }),
        ..Components::default()
    };
    level.entities.insert(1, Entity::new("Only", parts));
    let levels = BTreeMap::from([("test".to_owned(), level)]);
    let scripts = BTreeMap::from([("a.luau".to_owned(), source.to_owned())]);
    let mut game =
        HeadlessGame::new(levels, &scripts, "test", &[], ScriptLimits::default(), 1).unwrap();
    game.step().unwrap();
    assert_eq!(game.scripts_mut().take_faults(), []);
    let log = game.world().log.iter();
    let said = |text: &String| text.strip_prefix("a.luau #1: ").unwrap().to_owned();
    log.map(|(_, text)| said(text)).collect()
}

fn globals() -> BTreeSet<String> {
    Checker::new().unwrap().globals().into_iter().collect()
}

#[test]
fn games_have_every_name_that_the_checker_knows() {
    let known = globals();
    assert!(known.contains("world.raycast") && known.contains("math.floor"));
    let mut script = "function start()\n".to_owned();
    for name in known.iter().filter(|name| !HOOKS.contains(&name.as_str())) {
        script += &format!("if {name} == nil then print('{name}') end\n");
    }
    assert_eq!(run(&(script + "end")), [""; 0]);
}

#[test]
fn the_checker_knows_every_name_that_games_have() {
    let known = globals();
    let mut script = "function start()\n".to_owned();
    for table in known.iter().filter(|name| !name.contains('.')) {
        script += &format!(
            "if type({table}) == 'table' then for key in {table} do print(`{table}.{{key}}`) end end\n"
        );
    }
    let there: BTreeSet<String> = run(&(script + "end")).into_iter().collect();
    assert!(there.len() > 150, "{there:?}");
    let unknown: Vec<_> = there.difference(&known).collect();
    assert_eq!(unknown, [""; 0]);
}

#[test]
fn everything_of_luau_is_explained() {
    let api = game_script::TYPE_DEFINITIONS;
    let ours = |name: &str| {
        let first = name.split('.').next().unwrap();
        ["", "function "].iter().any(|kind| {
            [":", "(", "<"]
                .iter()
                .any(|end| api.contains(&format!("\ndeclare {kind}{first}{end}")))
        })
    };
    let known = globals();
    let silent: Vec<_> = (known.iter())
        .filter(|name| !ours(name) && Checker::about_luau(name).is_none())
        .collect();
    assert_eq!(silent, [""; 0]);
}

#[test]
fn the_scripts_of_the_example_are_right() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../game-script/examples/key_and_door");
    let mut checker = Checker::new().unwrap();
    let settings = std::fs::read_to_string(root.join(".luaurc")).unwrap();
    checker.set_settings("", Some(&settings)).unwrap();
    let mut count = 0;
    for folder in ["scripts", "scripts/lib"] {
        for entry in std::fs::read_dir(root.join(folder)).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ending| ending == "luau") {
                let name = path.file_name().unwrap().to_str().unwrap();
                let text = std::fs::read_to_string(&path).unwrap();
                checker.set(&format!("{folder}/{name}"), Some(&text));
                count += 1;
            }
        }
    }
    let wrong: Vec<_> = checker
        .check_all()
        .into_iter()
        .filter(|(_, list)| !list.is_empty())
        .collect();
    assert_eq!(wrong, []);
    assert!(count >= 8);
    // The runtime takes them, too, while the checker is there.
    let mut game = HeadlessGame::from_folder(
        &root,
        "gate",
        &["move_x", "move_z", "jump", "use", "look_x", "look_y"],
        ScriptLimits::default(),
        1,
    )
    .unwrap();
    for _ in 0..60 {
        game.step().unwrap();
    }
    assert_eq!(checker.check_all().len(), 0);
}
