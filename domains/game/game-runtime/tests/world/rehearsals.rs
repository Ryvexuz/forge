//! Games that are played by the instructions of a file.

use game_runtime::world::{Outcome, Rehearsed, Source, rehearse};

use crate::support::{Folder, copy_folder, key_and_door};

fn play(name: &str, instructions: &str) -> Result<Rehearsed, String> {
    let folder = Folder::new(name);
    copy_folder(&key_and_door(), &folder.0);
    let file = folder.0.join("play.txt");
    std::fs::write(&file, instructions).unwrap();
    rehearse(Source::Level(&folder.0.join("levels/gate.bslevel")), &file)
}

#[test]
fn the_rehearsal_of_the_example_game_wins_it_every_time() {
    let level = key_and_door().join("levels/gate.bslevel");
    let file = key_and_door().join("rehearsals/win.txt");
    let first = rehearse(Source::Level(&level), &file).unwrap();
    assert!(matches!(first.outcome, Outcome::Won(_)), "{first}");
    assert_eq!(first.level, "vault");
    assert_eq!(rehearse(Source::Level(&level), &file).unwrap(), first);
}

#[test]
fn what_goes_wrong_is_named_with_its_line() {
    for (name, instructions, reason) in [
        (
            "gone",
            "wait 5\nexpect gone Door",
            "line 2, step 5: `Door` is there",
        ),
        (
            "won",
            "until 7 won",
            "line 1, step 7: after 7 steps it is Playing",
        ),
        (
            "wall",
            "go Player 0 -10",
            "line 1, step 1801: `Player` did not get there",
        ),
        (
            "who",
            "go Nobody 0 0",
            "line 1, step 0: there is no `Nobody`",
        ),
        ("heard", "expect heard door_open", "no `door_open`"),
        (
            "speed",
            "hold w\nwait 30\nexpect Player speed < 1",
            "line 3, step 30: speed of `Player` is ",
        ),
    ] {
        let error = play(&format!("rehearse_{name}"), instructions).unwrap_err();
        assert!(error.contains(reason), "{error}");
    }
}
