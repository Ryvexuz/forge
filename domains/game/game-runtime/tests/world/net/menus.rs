//! Hosting and joining from the menus of a game, while the program runs.

use game_runtime::world::{Outcome, Rehearsed, Saves, Source, rehearse};

use super::*;

const TITLE: &str = r#"
    local said = ""
    local function button(text, run) return ui.button { text, on_press = function()
        local ok, why = run()
        said = if ok == false then "refused: " .. why else ""
    end } end
    function frame_update()
        local state, why = net.state()
        ui.show("title", ui.column {
            button("Volume", function() save.set("volume", save.get("volume", 0) + 1) end),
            button("Host", function() return net.host({ level = "arena", name = "Ada", players = 3 }) end),
            button("Host nowhere", function() return net.host({ level = "moon" }) end),
            button("Join", function() return net.join("10.0.0.1:7777", { name = "Bo" }) end),
            button("Join nobody", function() return net.join("10.0.0.9") end),
            button("Join nonsense", function() return net.join("10.0.0.1#12") end),
            button("Stop", net.leave),
            ui.label { `{state}, {why or "well"}, volume {save.get("volume", 0)}, {said}` },
        }, { modal = true })
    end
"#;

const ARENA: &str = r#"
    function on_player_joined(player)
        net.set_owner(world.spawn("hero", vector.create(player * 2, 0, 0)), player)
    end
    function on_player_left(player)
        for _, hero in world.find_all("hero") do
            if net.owner(hero) == player then hero:destroy() end
        end
    end
    calls({ win = { to = "server", from = "anyone", run = function()
        save.set("wins", save.get("wins", 0) + 1)
        game.win("done")
    end } })
    local said = ""
    function frame_update()
        local names = {}
        for _, player in net.players() do table.insert(names, net.player_name(player)) end
        ui.show("arena", ui.column {
            ui.button { "Home", on_press = net.leave },
            ui.button { "Win", on_press = function() entity:call("win") end },
            ui.button { "Join", on_press = function() local _, why = net.join("10.0.0.1"); said = why end },
            ui.label { `{net.state()} at {net.address() or "?"}, {table.concat(names, " and ")}, volume {save.get("volume", 0)}, wins {save.get("wins", 0)}, {said}` },
        }, { modal = true })
    end
"#;

/// A title and an arena, where everybody gets a figure.
fn project(name: &str) -> (Folder, PathBuf) {
    let folder = Folder::new(&format!("net-{name}"));
    let scripts = [("title", TITLE), ("arena", ARENA)];
    let assets = write_scripts(&folder, &scripts);
    let assets = pairs(&assets);
    folder.level(
        "arena",
        &assets,
        "prefab hero\n  node 1 \"Hero\"\n    tags hero\nentity 1 \"Rules\"\n  script arena\n",
    );
    let level = folder.level("title", &assets, "entity 1 \"Menu\"\n  script title\n");
    (folder, level)
}

fn play(name: &str, instructions: &str) -> Result<Rehearsed, String> {
    let (folder, level) = project(name);
    folder.write("play.txt", instructions.as_bytes());
    rehearse(Source::Level(&level), &folder.0.join("play.txt"))
}

#[test]
fn a_game_is_hosted_joined_and_left_from_menus() {
    let story = r#"
        computer Bo
        wait 2
        press Volume
        Bo: press Volume
        Bo: press Volume
        wait 2
        expect reads "alone, well, volume 1"
        Bo: expect reads "alone, well, volume 2"

        # Nobody is there yet, and Bo has not lost anything.
        Bo: press Join
        wait 10
        Bo: expect reads "joining, well"
        Bo: press Stop
        wait 2
        Bo: expect reads "alone, well"

        press Host
        until 60 level arena
        wait 2
        expect reads "hosting at 10.0.0.1:7777, Ada, volume 1, wins 0"
        press Join
        wait 2
        expect reads "already played with others; leave it before you join another one"

        Bo: press Join
        Bo: until 120 level arena
        Bo: until 120 there me
        wait 30
        Bo: expect reads "playing at ?, Ada and Bo, volume 2, wins 0"
        expect reads "Ada and Bo"

        # The server keeps what happened there, each player their own settings.
        Bo: press Win
        wait 30
        Bo: expect won
        expect reads "volume 1, wins 1"
        Bo: expect reads "volume 2, wins 0"

        # Bo leaves and comes back.
        Bo: press Home
        Bo: until 60 level title
        wait 60
        Bo: expect reads "alone, well, volume 2"
        expect reads "10.0.0.1:7777, Ada, volume"
        Bo: press Join
        Bo: until 120 level arena
        Bo: until 120 there me
        wait 30

        # The host goes home, and Bo hears why the game is over.
        press Home
        until 60 level title
        wait 2
        expect reads "alone, well, volume 1"
        Bo: until 120 level title
        wait 2
        Bo: expect reads "alone, the server has stopped, volume 2"

        # Once more the other way round.
        press Host
        until 60 level arena
        Bo: press Join
        Bo: until 120 there me
        Bo: expect level arena
        wait 30
        Bo: expect reads "Ada and Bo"
    "#;
    let first = play("menus", story).unwrap();
    assert_eq!(first.level, "arena");
    assert_eq!(play("menus", story).unwrap(), first);
}

#[test]
fn what_does_not_work_is_said_in_the_menu() {
    let story = r#"
        computer Bo
        wait 2
        press "Host nowhere"
        wait 2
        expect reads "refused: there is no level `moon`"
        press "Join nonsense"
        wait 2
        expect reads "refused: a server key has 64 hexadecimal digits"
        press "Join nobody"
        until 60 reads "joining, well"
        until 1800 reads "alone, "
        expect reads "alone, there is no answer"
        expect level title
    "#;
    play("refusals", story).unwrap();
}

/// Without a way to others, as in most tests, a game stays alone.
#[test]
fn a_game_that_runs_as_a_test_says_that_it_has_no_others() {
    for button in ["Host", "Join"] {
        let story = format!("wait 2\npress {button}\nwait 2\nexpect reads \"runs as a test\"");
        let done = play("alone", &story).unwrap();
        assert_eq!(done.outcome, Outcome::Playing);
        assert_eq!(done.level, "title");
    }
}

#[test]
fn settings_that_a_player_changes_at_a_server_are_kept() {
    let script = r#"
        function start() save.set("wins", 5) end
        calls({ louder = { to = "all", run = function() save.set("volume", save.get("volume", 0) + 1) end } })
        function on_player_joined(player)
            net.set_owner(world.spawn("hero", vector.create(player * 2, 0, 0)), player)
            if player == 2 then task.delay(1, function() entity:call("louder") end) end
        end
    "#;
    let body = "world\n  remember\nprefab hero\n  node 1 \"Hero\"\n    tags hero\n\
                entity 1 \"Rules\"\n  script rules\n";
    let settings = NetSettings::default();
    let mut table = Table::new(
        "own-saves",
        no_line(),
        settings,
        None,
        &[("rules", script)],
        body,
    );
    let mine = Folder::new("own-saves-of-a-guest");
    {
        // Something of the player's own world with the same name, which the server has no say in.
        let options = GameOptions {
            saves: Saves::open(&mine.0, "main").unwrap(),
            ..GameOptions::default()
        };
        let mut own = Game::new(Project::open(&table.level).unwrap(), options).unwrap();
        own.frame(STEP).unwrap();
        own.save().unwrap();
    }
    let file = mine.0.join("saves/main.bssave");
    let before = std::fs::read_to_string(&file).unwrap();
    let world = |text: &str| -> Vec<String> {
        let lines = text.lines().skip_while(|line| !line.starts_with("world "));
        let lines = lines.filter(|line| !line.starts_with("sha256 "));
        lines.map(str::to_owned).collect()
    };
    assert!(!world(&before).is_empty(), "{before}");

    let options = GameOptions {
        saves: Saves::open(&mine.0, "main").unwrap(),
        ..options(join_role(&table.net, 11, 1))
    };
    let game = Game::new(Project::open(&table.level).unwrap(), options).unwrap();
    table.guests.push(game);
    table.all_playing();
    table.wait(200);
    let after = std::fs::read_to_string(&file).unwrap();
    assert!(after.contains("\"volume\" 1.0\n"), "{after}");
    assert!(after.contains("\"wins\" 5.0\n"), "{after}");
    assert_eq!(world(&after), world(&before));
}
