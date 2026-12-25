//! Tags that scripts give and take away.

use game_runtime::world::{Game, GameOptions, Project, Saves};
use game_script::GameHost as _;

use crate::net::{pairs, printed, write_scripts};
use crate::support::{Folder, start, wait};

/// A machine that breaks when told so, and somebody who counts.
pub const BODY: &str = "entity 1 \"One\"\n  tags machine\n  script machine\n\
    entity 2 \"Two\"\n  tags machine\n  script machine\n\
    entity 9 \"Rules\"\n  script rules\n";

pub const SCRIPTS: [(&str, &str); 2] = [
    (
        "machine",
        r#"
        function on_event(name)
            entity:remove_tag("machine")
            entity:add_tag("scrap")
            -- Both are so at once.
            print(name, entity:has_tag("machine"), #world.find_all("machine"), #world.find_all("scrap"))
        end"#,
    ),
    (
        "rules",
        r#"
        function on_event(name)
            if name == "count" then
                print(#world.find_all("machine"), #world.find_all("scrap"))
            else
                world.find("One"):send(name)
            end
        end"#,
    ),
];

pub fn say(game: &mut Game, name: &str) {
    let event = game_script::Event {
        name: name.to_owned(),
        data: None,
        sender: None,
        everywhere: false,
    };
    game.send_event(Some(9), event);
}

/// Who has a tag.
pub fn with(game: &Game, tag: &str) -> Vec<u64> {
    let mut all = game.world().find_by_tag(tag);
    all.sort_unstable();
    all
}

#[test]
fn whoever_looks_for_a_tag_sees_changes_at_once() {
    let folder = Folder::new("tags");
    let scripts = write_scripts(&folder, &SCRIPTS);
    let mut game = start(&folder.level("tags", &pairs(&scripts), BODY));
    wait(&mut game, 2);
    assert_eq!(with(&game, "machine"), [1, 2]);
    say(&mut game, "break");
    wait(&mut game, 3);
    assert_eq!(printed(&mut game), ["break false 1 1"]);
    assert_eq!(
        (with(&game, "machine"), with(&game, "scrap")),
        (vec![2], vec![1])
    );
    // What is gone has no tags.
    game.world_mut().destroy(1);
    wait(&mut game, 2);
    assert!(with(&game, "scrap").is_empty());
}

#[test]
fn saved_games_have_changed_tags() {
    let folder = Folder::new("tags-saved");
    let scripts = write_scripts(&folder, &SCRIPTS);
    let body = format!("world\n  gravity 0 -9.81 0\n  remember\n{BODY}");
    let level = folder.level("tags", &pairs(&scripts), &body);
    let data = folder.0.join("data");
    let play = || {
        let options = GameOptions {
            saves: Saves::open(&data, "one").unwrap(),
            ..GameOptions::default()
        };
        let mut game = Game::new(Project::open(&level).unwrap(), options).unwrap();
        wait(&mut game, 3);
        game
    };
    let mut game = play();
    say(&mut game, "break");
    wait(&mut game, 3);
    game.save().unwrap();
    drop(game);
    let game = play();
    assert_eq!(
        (with(&game, "machine"), with(&game, "scrap")),
        (vec![2], vec![1])
    );
}
