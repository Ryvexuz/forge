//! Nobody stops the time of others.

use super::*;

const SCRIPT: &str = r#"
    function on_player_joined(player)
        net.set_owner(world.spawn("hero", vector.create(player * 2, 0, 0)), player)
    end
    calls({ stop = { to = "server", from = "anyone", run = function()
        print("host", game.pause(), game.set_speed(0.5), game.speed())
    end } })
    function on_event()
        print("event", game.pause(), game.set_speed(0.5), game.speed(), game.is_paused())
    end
"#;

/// As the README of game-script has it, only faster.
const DAY: &str = r#"
    replicate({ hours = "all" })
    function on_player_joined(player)
        net.set_owner(world.spawn("hero", vector.create(player * 2, 0, 0)), player)
    end
    function fixed_update(dt)
        entity:set("hours", (entity:get("hours") or 15) + dt / 2)
    end
    function frame_update()
        local turn = ((entity:get("hours") or 15) - 6) / 12 * math.pi
        world.daylight({ from = vector.create(math.cos(turn), math.sin(turn), 0.4) })
    end
"#;

/// Scripts of the server alone change nothing about the pictures of guests.
const ALONE: &str = r#"
    function on_player_joined(player)
        net.set_owner(world.spawn("hero", vector.create(player * 2, 0, 0)), player)
    end
    function start() world.daylight({ from = vector.create(-1, 0.1, 0) }) end
"#;

fn sun(game: &Game) -> foundation::vec::Vec3 {
    let sun = game.picture().sun.unwrap();
    foundation::vec::Vec3::from_array(sun.direction).normalize()
}

#[test]
fn guests_see_the_evening_of_a_script_that_runs_for_them() {
    for (script, together) in [(DAY, true), (ALONE, false)] {
        let body = "world\n  sky-air 1\n  sun 0 -1 0 intensity 4\nprefab hero\n  node 1 \"Hero\"\n    tags hero\n\
                    entity 1 \"Day\"\n  script day\n";
        let scripts = [("day", script)];
        let settings = NetSettings::default();
        let mut table = Table::new("day", no_line(), settings, Some("Ada"), &scripts, body);
        table.wait(120);
        // Somebody who comes later sees the same.
        table.join(2);
        table.all_playing();
        table.wait(30);
        for _ in 0..4 {
            table.wait(20);
            let (host, guest) = (sun(&table.server), sun(&table.guests[0]));
            assert!(host.y > -0.8, "the script did nothing: {host:?}");
            let apart = (host - guest).length();
            assert_eq!(apart < 0.05, together, "{host:?} and {guest:?}");
            assert!(
                together || guest.y < -0.999,
                "as the level has it: {guest:?}"
            );
        }
    }
}

fn press(game: &mut Game) {
    let event = game_script::Event {
        name: "pause".to_owned(),
        data: None,
        sender: None,
        everywhere: true,
    };
    game.send_event(None, event);
}

#[test]
fn a_host_can_pause_until_somebody_joins() {
    let body =
        "prefab hero\n  node 1 \"Hero\"\n    tags hero\nentity 1 \"Rules\"\n  script rules\n";
    let mut table = Table::new(
        "time",
        no_line(),
        NetSettings::default(),
        Some("Ada"),
        &[("rules", SCRIPT)],
        body,
    );
    table.wait(5);
    press(&mut table.server);
    table.wait(5);
    assert_eq!(printed(&mut table.server), ["event true true 0 true"]);
    assert_eq!(table.server.frame(STEP).unwrap(), 0);

    // The server answers in the pause, which ends with the first guest.
    table.join(2);
    table.all_playing();
    assert_eq!(table.server.frame(STEP).unwrap(), 1);
    press(&mut table.server);
    press(&mut table.guests[0]);
    table.wait(5);
    for game in [&mut table.server, &mut table.guests[0]] {
        assert_eq!(printed(game), ["event false false 1 false"]);
    }
}
