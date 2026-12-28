//! Pausing and the end of the program, as scripts ask for them.

mod common;

use common::*;
use game_script::{Event, Side};

fn event(name: &str) -> Event {
    Event {
        name: name.to_owned(),
        data: None,
        sender: None,
        everywhere: false,
    }
}

#[test]
fn a_pause_stops_time_but_not_menus() {
    let mut game = single(
        r#"
        local steps = 0
        calls({ knock = { to = "server", from = "anyone", run = function() print("called") end } })
        function start()
            task.delay(0.05, function() print("late", steps < 8) end)
        end
        function fixed_update()
            steps += 1
            if steps == 2 then print(game.pause(), game.is_paused(), game.speed()) end
        end
        function on_event(name)
            print(name, steps)
            if name == "knock" then entity:call("knock") end
            if name == "on" then print(game.pause(false), game.speed()) end
        end
        local frames = 0
        function frame_update(dt, real)
            frames += 1
            if frames == 2 or frames == 3 then print(dt > 0, real > 0) end
        end
        "#,
    );
    steps(&mut game, 10);
    assert!(game.world().paused);
    game.scripts_mut().send_event(None, event("knock"));
    steps(&mut game, 3);
    game.scripts_mut().send_event(None, event("on"));
    steps(&mut game, 5);
    no_faults(&mut game);
    let expected = [
        "true true 0",
        "true true",
        "false true",
        "knock 2",
        "called",
        "on 2",
        "false 1",
        "late true",
    ];
    assert_eq!(printed(&game), expected);
}

#[test]
fn a_script_can_have_the_last_word_when_the_player_wants_to_quit() {
    let source = r#"
        function on_quit()
            print("sure?")
            game.quit()
        end
    "#;
    let mut game = single(source);
    steps(&mut game, 1);
    let (scripts, world) = game.parts();
    assert!(scripts.asked_to_quit(world));
    assert!(world.ended);
    assert_eq!(printed(&game), ["sure?"]);

    let mut game = single("function start() end");
    steps(&mut game, 1);
    let (scripts, world) = game.parts();
    assert!(!scripts.asked_to_quit(world));

    // One that fails does not keep the player in the game for ever.
    let mut game = single("function on_quit() error('no') end");
    steps(&mut game, 1);
    let (scripts, world) = game.parts();
    assert!(scripts.asked_to_quit(world));
    assert!(!scripts.asked_to_quit(world));
    assert_eq!(scripts.take_faults().len(), 1);
}

#[test]
fn what_concerns_one_computer_is_refused_where_nobody_sits_at_it() {
    let source = r#"
        local once
        local function try()
            if once then return end
            once = true
            for _, what in {
                function() return game.pause() end,
                function() return game.quit() end,
                function() return input.mouse() end,
                function() return world.picture({ exposure = 2 }) end,
            } do print(pcall(what)) end
        end
    "#;
    let mut game = single(&format!("{source} function control() try() end"));
    // Scripts load at the end of the first step.
    steps(&mut game, 2);
    no_faults(&mut game);
    let said = printed(&game);
    assert_eq!(said.len(), 4);
    for (line, name) in said
        .iter()
        .zip(["game.pause", "game.quit", "input.mouse", "world.picture"])
    {
        let part = format!("`{name}` is about this computer only");
        assert!(line.starts_with("false") && line.contains(&part), "{line}");
    }

    let mut game = single(&format!("{source} function fixed_update() try() end"));
    game.parts().1.side = Side {
        server: true,
        shows: false,
    };
    steps(&mut game, 1);
    let said = printed(&game);
    assert_eq!(said.len(), 4);
    let part = "nobody plays at this computer";
    assert!(said.iter().all(|line| line.contains(part)), "{said:?}");

    let mut game = single(
        r#"
        function start()
            print(pcall(game.set_speed, 0))
            print(pcall(world.picture, { exposure = -1 }))
            print(pcall(world.picture, { light = 1 }))
            print(pcall(world.daylight, { clouds = 2 }))
            print(pcall(world.daylight, { from = vector.zero }))
            print(pcall(world.daylight, { moon = 30 }))
            print(pcall(world.daylight, { moon_from = vector.zero }))
            print(pcall(input.controls, "jump", "wheel"))
        end
        "#,
    );
    steps(&mut game, 1);
    let said = printed(&game).join("\n");
    for part in [
        "the speed must be from 0.05 to 4; use game.pause to stop time",
        "option `exposure` must be from 0 to 16",
        "`light`",
        "option `clouds` must be from 0 to 1",
        "option `from` is the way to the sun",
        "option `moon` must be from 0 to 29.5",
        "option `moon_from` is the way to the moon",
        "a device is \"keyboard\" or \"gamepad\", not \"wheel\"",
    ] {
        assert!(said.contains(part), "{part}\n---\n{said}");
    }
}
