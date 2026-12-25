//! Things that a player's computer spawns for itself, and things that end by themselves.

use game_runtime::world::Saves;

use super::*;
use crate::support::{Folder, start, wait};

/// Falls, tells when it lands, turns blue and ends.
const SHELL: &str = r#"
    function start()
        print("start", net.is_server())
        task.every(0.25, function() entity:set("ticks", (entity:get("ticks") or 0) + 1) end)
    end
    function on_collision(other) if not entity:get("landed") then
        entity:set("landed", true)
        print("landed on", other.name)
    end end
    function on_destroy() print("ticks", entity:get("ticks")) end
"#;
const RULES: &str = r#"
    function client_start()
        world.spawn("shell", vector.create(3, 2, 0), { lifetime = 1.6 })
    end
    function on_event() world.spawn("shell", vector.create(-3, 2, 0), { lifetime = 1.6 }) end
"#;
const BODY: &str = "world\n  gravity 0 -9.81 0\n  remember\n\
    prefab shell\n  node 1 \"Shell\"\n    collider sphere 0.1 dynamic 0.1\n    script shell\n\
    entity 1 \"Rules\"\n  script rules\n\
    entity 2 \"Floor\"\n  position 0 -0.5 0\n  collider box 20 1 20 static\n";
const SCRIPTS: [(&str, &str); 2] = [("rules", RULES), ("shell", SHELL)];

fn shells(game: &Game) -> usize {
    let entities = game.world().entities().iter();
    entities
        .filter(|(_, entity)| entity.name == "Shell")
        .count()
}

#[test]
fn a_player_has_shells_that_fall_and_end() {
    let settings = NetSettings::default();
    let mut table = Table::new("lives", bad_line(), settings, None, &SCRIPTS, BODY);
    table.join(1);
    table.until(900, "the guest plays", |table| {
        table.guests[0].connection() == Connection::Playing && shells(&table.guests[0]) == 1
    });
    table.wait(120);
    let lines = ["start false", "landed on Floor", "ticks 6"];
    assert_eq!(printed(&mut table.guests[0]), lines);
    assert_eq!(shells(&table.guests[0]) + shells(&table.server), 0);
    // The server had none of it.
    assert_eq!(printed(&mut table.server), Vec::<String>::new());

    let event = game_script::Event {
        name: "drop".to_owned(),
        data: None,
        sender: None,
        everywhere: false,
    };
    table.server.send_event(None, event);
    table.until(120, "the guest sees one of the server", |table| {
        shells(&table.guests[0]) == 1
    });
    table.wait(120);
    assert_eq!(shells(&table.guests[0]) + shells(&table.server), 0);
    let lines = ["start true", "landed on Floor", "ticks 6"];
    assert_eq!(printed(&mut table.server), lines);
    assert_eq!(printed(&mut table.guests[0]), Vec::<String>::new());
}

#[test]
fn a_saved_game_knows_how_long_things_have_left() {
    let folder = Folder::new("lives-saved");
    let shell = "function start() world.spawn('shell', vector.create(0, 2, 0), { lifetime = 1 }) end\n\
                 function on_return() end";
    let assets = write_scripts(&folder, &[("rules", shell), ("shell", "")]);
    let level = folder.level("lives", &pairs(&assets), BODY);
    let data = folder.0.join("data");
    let play = || {
        let options = GameOptions {
            saves: Saves::open(&data, "one").unwrap(),
            ..GameOptions::default()
        };
        Game::new(Project::open(&level).unwrap(), options).unwrap()
    };
    let mut game = play();
    wait(&mut game, 41);
    game.save().unwrap();
    drop(game);
    let mut game = play();
    // 20 of the 60 steps are left.
    wait(&mut game, 19);
    assert_eq!(shells(&game), 1);
    wait(&mut game, 2);
    assert_eq!(shells(&game), 0);
}

#[test]
fn a_player_who_is_alone_has_them_too() {
    let folder = Folder::new("lives-alone");
    let assets = write_scripts(&folder, &SCRIPTS);
    let mut game = start(&folder.level("lives", &pairs(&assets), BODY));
    wait(&mut game, 120);
    let lines = ["start true", "landed on Floor", "ticks 6"];
    assert_eq!(printed(&mut game), lines);
    assert_eq!(shells(&game), 0);
}
