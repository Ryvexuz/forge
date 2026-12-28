//! Games that are played by the instructions of a file.

use std::path::Path;
use std::time::Duration;

use game_runtime::world::{CostReport, Outcome, Rehearsed, Source, refresh, rehearse};
use game_script::ScriptCost;

use crate::breaking::wav;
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
    for name in ["lose.txt", "together.txt", "german.txt"] {
        let file = key_and_door().join("rehearsals").join(name);
        let first = rehearse(Source::Level(&level), &file).unwrap();
        assert_eq!(first.outcome, Outcome::Playing);
        assert_eq!(rehearse(Source::Level(&level), &file).unwrap(), first);
    }
}

/// The level that an agent has made can be won and lost, and its keeper goes about.
#[test]
fn the_last_ferry_lands_or_goes_by() {
    let ferry = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/ferry");
    let level = ferry.join("levels/landing.bslevel");
    std::thread::scope(|scope| {
        for name in ["lands.txt", "goes_by.txt", "keeper.txt"] {
            let (level, file) = (&level, ferry.join("rehearsals").join(name));
            scope.spawn(move || {
                let done = rehearse(Source::Level(level), &file);
                assert_eq!(
                    done.map(|done| done.outcome),
                    Ok(Outcome::Playing),
                    "{name}"
                );
            });
        }
    });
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

/// Two buttons that appear late, two lamps, and a box that counts how often `use` was pressed.
const ROOM: &str = r#"
    function start()
        entity:set("used", 0)
        task.delay(0.5, function()
            ui.show("menu", ui.row {
                ui.button { "Left", on_press = function() print("left") entity:set("left", true) end },
                ui.column { grow = 1 },
                ui.button { "Right", on_press = function() entity:set("right", true) end },
            })
        end)
    end
    function fixed_update()
        entity:set("jump", input.controls("jump")[1].label)
        entity:set("held", input.down("jump"))
        entity:set("made_by", input.gamepad() or "nobody")
        if input.pressed("use") then
            entity:set("used", entity:get("used") + 1)
            audio.play("one")
            audio.play("two")
            if input.down("bad") then
                audio.play("quiet")
                audio.play("damaged")
            end
            if entity:get("used") == 4 then game.lose("Too often") end
        end
    end
    local up, around = 0, 0
    function frame_update()
        if input.down("fixed") then return end
        -- Helps with aiming at what is on the right.
        if input.down("help") then around += (-90 - around) * 0.3 end
        up = math.clamp(up - input.value("look_y") * 5, -80, 80)
        around -= input.value("look_x") * 5
        world.find("Eye").rotation = vector.create(up, around, 0)
    end
"#;

const TUNE: &[u8] =
    include_bytes!("../../../../../platform/game-audio/tests/fixtures/tune_vorbis.ogg");
const DAMAGED: &[u8] =
    include_bytes!("../../../../../platform/game-audio/tests/fixtures/broken_vorbis.ogg");

fn play_room(name: &str, instructions: &str) -> Result<Rehearsed, String> {
    let folder = Folder::new(name);
    folder.write("room.luau", ROOM.as_bytes());
    folder.write("one.ogg", TUNE);
    folder.write("two.ogg", TUNE);
    folder.write("quiet.wav", &wav());
    folder.write("damaged.ogg", DAMAGED);
    folder.write(
        "levels/input.toml",
        b"[actions]\nuse = [\"e\"]\nhelp = [\"h\"]\nfixed = [\"f\"]\nbad = [\"b\"]\nlook_x = [\"mouse:x\"]\nlook_y = [\"mouse:y\"]\n",
    );
    let level = folder.level(
        "room",
        &[
            ("room", "room.luau"),
            ("one", "one.ogg"),
            ("two", "two.ogg"),
            ("quiet", "quiet.wav"),
            ("damaged", "damaged.ogg"),
        ],
        "entity 1 \"Room\"\n  script room\n\
         entity 2 \"Eye\"\n  position 0 1 0\n  camera fov 60 near 0.1 far 100\n\
         entity 3 \"Lamp\"\n  position 5 0 -5\n  light point 3\n\
         entity 4 \"Lamp\"\n  position -5 4 5\n  light point 3\n",
    );
    let file = folder.0.join("play.txt");
    std::fs::write(&file, instructions).unwrap();
    rehearse(Source::Level(&level), &file)
}

#[test]
fn instructions_do_what_somebody_would_do() {
    let play = "
        size 640 480
        press Right
        expect Room right = true
        size 1600 500
        press Right
        press Left
        expect Room left = true
        tap e
        expect heard one
        expect heard two
        note Room used
        expect Room used = noted
        hold e
        wait 2
        let go e
        expect Room used = noted + 1
        expect Room used > noted
        expect Room used < noted + 1.5
        expect Room used != noted
        hold e
        let go e
        tap e
        expect Room used = 4
        expect heard one or won
        listen
        aim Lamp
        aim Lamp#2 -1
        expect Lamp x > 4
        expect Lamp#2 y = 4
        expect there Lamp#2
        expect gone Lamp#3
        show Lamp
        expect won or lost
    ";
    play_room("rehearse_room", play).unwrap();
    for (name, instructions, reason) in [
        (
            "listen",
            "tap e\nlisten\nexpect heard one",
            "no `one` was heard",
        ),
        (
            "again",
            "tap e\nexpect heard one\nexpect heard one",
            "only {\"two\"}",
        ),
        (
            "quiet",
            "hold b\ntap e\nexpect heard quiet",
            "nothing in the sound `quiet`",
        ),
        (
            "damaged",
            "hold b\ntap e\nexpect heard damaged",
            "sound `damaged` cannot be played",
        ),
        (
            "noted",
            "tap e\nnote Room used\ntap e\nexpect Room used = noted",
            "used of `Room` is 2",
        ),
        ("unnoted", "expect Room used = noted - 1", "was not noted"),
        ("words", "note Room jump", "only numbers"),
        ("missing", "press Middle", "it has `Left`, `Right`"),
        ("aim", "aim Lamp#3", "there is no `Lamp#3`"),
        (
            "aim_help",
            "hold h\naim -5 1 0",
            "Something else turns it, too",
        ),
        (
            "aim_fixed",
            "hold f\naim -5 1 0",
            "The mouse does not turn it",
        ),
        (
            "repeat",
            "repeat 50 until won\n  wait 20\nend",
            "line 1, step 50: after 50 steps it is Playing",
        ),
        (
            "repeat_inside",
            "repeat 50 until won\n  wait 20\n  expect lost\nend",
            "line 3, step 20: it is Playing",
        ),
        (
            "repeat_nothing",
            "wait 1\nrepeat 50 until won\n  expect playing\nend",
            "line 2, step 1: nothing in this `repeat` takes a step",
        ),
        (
            "repeat_lost",
            "repeat 9000 until won\n  tap e\nend",
            "steps it is Lost(\"Too often\"), and the game is lost",
        ),
        (
            "either",
            "expect won or gone Eye",
            "it is Playing, and `Eye` is there",
        ),
        (
            "lost",
            "tap e\ntap e\ntap e\nhold e\nuntil 90000 won or gone Room",
            "after 300 steps it is Lost(\"Too often\"), and `Room` is there, and the game is lost",
        ),
    ] {
        let error = play_room(&format!("rehearse_room_{name}"), instructions).unwrap_err();
        assert!(error.contains(reason), "{error}");
    }
}

#[test]
fn a_repeat_ends_as_soon_as_its_check_is_true() {
    // `used` goes up in every round, and the last ones are cut short.
    let play = "
        repeat 600 until Room used = 2
            tap e
            repeat 100 until heard two
                wait 1
            end
            wait 30
        end
        expect Room used = 2
        repeat 600 until Room used = 3
            tap e
            wait 500
        end
        repeat 5 until playing
            expect lost
        end
        expect Room used = 3
    ";
    let done = play_room("rehearse_repeat", play).unwrap();
    assert!(done.steps < 60, "{}", done.steps);
}

#[test]
fn a_player_changes_the_gamepad() {
    let play = "
        wait 2
        expect Room jump = Space
        expect Room made_by = nobody
        tap pad:south
        expect Room jump = A
        expect Room made_by = xbox
        gamepad playstation
        expect Room jump = Cross
        hold pad:south
        wait 1
        expect Room held = true
        gamepad nintendo
        expect Room held = false
        expect Room jump = B
        expect Room made_by = nintendo
        tap pad:south
        expect Room jump = B
        gamepad other
        expect Room jump = \"Bottom button\"
        gamepad none
        expect Room jump = Space
        expect Room made_by = nobody
        gamepad xbox360
        expect Room jump = Space
        tap pad:south
        expect Room jump = A
    ";
    play_room("rehearse_gamepad", play).unwrap();
    let error = play_room("rehearse_no_gamepad", "gamepad none\ntap pad:south").unwrap_err();
    assert!(
        error.contains("line 2") && error.contains("no gamepad"),
        "{error}"
    );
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
