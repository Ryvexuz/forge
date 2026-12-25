//! Games that are played by the instructions of a file.

use std::time::Duration;

use game_runtime::world::{CostReport, Outcome, Rehearsed, Source, refresh, rehearse};
use game_script::ScriptCost;

use crate::support::{Folder, copy_folder, key_and_door, start, step};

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
    assert_eq!(
        (first.level.as_str(), first.outcome.clone()),
        ("gate", Outcome::Playing)
    );
    assert_eq!(rehearse(Source::Level(&level), &file).unwrap(), first);
}

#[test]
fn the_other_rehearsals_of_the_example_game_go_well() {
    let level = key_and_door().join("levels/gate.bslevel");
    for name in ["lose.txt", "together.txt"] {
        let file = key_and_door().join("rehearsals").join(name);
        let first = rehearse(Source::Level(&level), &file).unwrap();
        assert_eq!(first.outcome, Outcome::Playing);
        assert_eq!(rehearse(Source::Level(&level), &file).unwrap(), first);
    }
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
        ("menu", "expect open lost", "`lost` is not open"),
        (
            "press",
            "wait 1\npress Start",
            "nothing to press is called `Start`: it is empty",
        ),
        ("left", "join Bo\nleave Bo\nBo: wait 1", "line 3, step "),
        ("line", "network delay=5", "nobody joins here"),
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

#[test]
fn what_a_step_costs_is_counted_by_part_and_script_and_changes_nothing() {
    let level = key_and_door().join("levels/gate.bslevel");
    let [mut plain, mut counted] = [(); 2].map(|()| start(&level));
    counted.count_costs(true);
    for _ in 0..30 {
        step(&mut plain);
        step(&mut counted);
    }
    assert_eq!(plain.checksum(), counted.checksum());
    assert_eq!(plain.take_costs(), CostReport::default());
    let costs = counted.take_costs();
    assert_eq!(costs.steps.len(), 30);
    let parts: Duration = costs.parts.iter().map(|(_, time)| *time).sum();
    assert_eq!(parts, costs.steps.iter().sum::<Duration>());
    let guard =
        |cost: &&ScriptCost| cost.script == "scripts/guard.luau" && cost.hook == "fixed_update";
    let guard = costs.scripts.iter().find(guard).unwrap();
    assert_eq!(guard.calls, 30);
    assert!(guard.time > Duration::ZERO);
    assert!(counted.take_costs().steps.is_empty());
}

#[test]
fn changed_scripts_are_taken_over_by_all_levels_of_a_game() {
    let folder = Folder::new("refresh");
    copy_folder(&key_and_door(), &folder.0);
    let level = folder.0.join("levels/gate.bslevel");
    assert!(refresh(&level, false).unwrap().is_empty());
    let script = folder.0.join("scripts/key.luau");
    let text = std::fs::read_to_string(&script).unwrap();
    std::fs::write(&script, text + "\n-- Changed.\n").unwrap();
    let play = folder.0.join("rehearsals/win.txt");
    let error = rehearse(Source::Level(&level), &play).unwrap_err();
    assert!(error.contains("scripts/key.luau"), "{error}");
    let both = ["gate.bslevel", "vault.bslevel"].map(|name| {
        let files = vec!["scripts/key.luau".to_owned()];
        (name.to_owned(), files)
    });
    // Looking changes nothing.
    assert_eq!(refresh(&level, false).unwrap(), both.clone().into());
    assert_eq!(refresh(&level, true).unwrap(), both.into());
    assert!(refresh(&level, true).unwrap().is_empty());
    rehearse(Source::Level(&level), &play).unwrap();
}
