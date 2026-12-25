//! Scripts that change while the game runs.

use game_runtime::world::STEP;
use game_script::LogLevel;

use crate::support::{Folder, start};

const BODY: &str = "entity 1 \"Bell\"\n  script bell\n";

/// What scripts printed, without which one it was.
fn said(game: &mut game_runtime::world::Game) -> Vec<String> {
    let log = game.world_mut().take_log().into_iter();
    log.filter(|(level, _)| *level == LogLevel::Info)
        .map(|(_, text)| match text.split_once(": ") {
            Some((_, said)) => said.to_owned(),
            None => text,
        })
        .collect()
}

#[test]
fn a_changed_script_goes_on_and_stays_changed() {
    let folder = Folder::new("reload");
    folder.write(
        "scripts/bell.luau",
        b"local sound = require('./lib/sound')\n\
          function start() print('begins', sound) end\n",
    );
    folder.write("scripts/lib/sound.luau", b"return 'ding'\n");
    let assets = [
        ("bell", "scripts/bell.luau"),
        ("sound", "scripts/lib/sound.luau"),
    ];
    let level = folder.level("tower", &assets, BODY);
    let mut game = start(&level);
    game.frame(STEP).unwrap();
    assert_eq!(said(&mut game), ["begins ding"]);

    let bell = "local sound = require('./lib/sound')\n\
                function start() print('begins again', sound) end\n\
                function on_reload() print('goes on', sound) end\n";
    let done = game.reload_script("scripts/bell.luau", bell).unwrap();
    assert_eq!(done.entities, 1);
    let done = game
        .reload_script("scripts/lib/sound.luau", "return 'dong'")
        .unwrap();
    assert_eq!(done.scripts, ["scripts/bell.luau"]);
    game.frame(STEP).unwrap();
    assert_eq!(said(&mut game), ["goes on ding", "goes on dong"]);

    // One that does not work changes nothing.
    let broken = game
        .reload_script("scripts/bell.luau", "function start(")
        .unwrap_err();
    assert!(broken.to_string().contains("bell.luau"), "{broken}");
    game.frame(STEP).unwrap();
    assert!(said(&mut game).is_empty());

    // The level starts over with the version that ran last, not with that from the beginning.
    game.start_level("tower").unwrap();
    game.frame(STEP).unwrap();
    assert_eq!(said(&mut game), ["begins again dong"]);
}
