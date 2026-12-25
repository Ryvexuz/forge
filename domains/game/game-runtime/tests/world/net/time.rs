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
