//! Several players in a world that is loaded in parts, each somewhere else.

use std::fmt::Write as _;

use game_runtime::world::{
    Conditions, Connection, Game, GameOptions, NetSettings, Project, SimNet, SoundCommand,
};
use game_script::{GameHost as _, ScriptValue};

use crate::effects::{FILES, count, files};
use crate::support::Folder;

use super::{Table, bad_line, host_role, join_role, no_line, options, pairs, write_scripts};

/// Everybody gets a runner, who starts far from the others.
const RULES: &str = r#"
    function on_player_joined(player)
        local runner = world.spawn("runner", vector.create(player * 400, 1, 0))
        net.set_owner(runner, player)
    end
    function on_event(name)
        if name == "night" then world.set_layer("night", true) end
        if name == "break" then world.find("Post 20 arm"):destroy() end
        if name == "take" then world.find("Post 21"):destroy() end
    end
"#;
/// Goes on along x.
const RUNNER: &str = r#"
    replicate({ speed = "all" })
    function control(dt)
        entity.position += vector.create(entity:get("speed") * dt, 0, 0)
    end
"#;
const POST: &str = r#"
    replicate({ hits = "all" })
    function on_event(name) entity:set("hits", (entity:get("hits") or 0) + 1) end
"#;

/// A post with an arm every 20 metres along x.
fn body(world: &str) -> String {
    let mut text = format!(
        "world\n  {world}\n  layer night off\n\
         prefab runner\n  node 1 \"Runner\"\n    tags hero\n    script runner\n    property speed number 0\n\
         entity 1 \"Rules\"\n  always\n  script rules\n\
         entity 2 \"Ghost\"\n  position 800 0 5\n  layer night\n\
         entity 3 \"Moon\"\n  always\n  layer night\n\
         entity 4 \"Hill\"\n  position 800 0 0\n  collider box 900 1 1 static\n"
    );
    for n in 0..150 {
        let id = 10 + 2 * n;
        let _ = write!(
            text,
            "entity {id} \"Post {n}\"\n  position {} 0 0\n  script post\n\
             entity {} \"Post {n} arm\"\n  parent {id}\n  position 0 1 0\n",
            n * 20,
            id + 1,
        );
    }
    text
}

fn table(name: &str, conditions: Conditions, world: &str) -> Table {
    let scripts = [("rules", RULES), ("runner", RUNNER), ("post", POST)];
    let settings = NetSettings::default();
    let mut table = Table::new(name, conditions, settings, None, &scripts, &body(world));
    table.join(1);
    table.join(2);
    table.all_playing();
    table.wait(120);
    table
}

fn posts(game: &Game) -> Vec<usize> {
    let all = 0..150;
    all.filter(|n| game.world().find_by_name(&format!("Post {n}")).is_some())
        .collect()
}

fn tell(game: &mut Game, to: Option<u64>, name: &str) {
    let event = game_script::Event {
        name: name.to_owned(),
        data: None,
        sender: None,
        everywhere: false,
    };
    game.send_event(to, event);
}

fn run(table: &mut Table, guest: usize, speed: f64) {
    let me = table.guests[guest].world().local_player();
    let world = table.server.world_mut();
    let runner = world.find_by_name("Runner").unwrap();
    let all = [runner, runner + 1];
    let runner = all.into_iter().find(|id| world.owner(*id) == me).unwrap();
    let speed = Some(ScriptValue::Number(speed));
    world.set_property(runner, "speed", speed).unwrap();
}

#[test]
fn everybody_has_what_is_around_them() {
    for (name, line) in [("near", no_line()), ("near-bad", bad_line())] {
        let table = table(name, line, "parts 32 reach 100");
        // Players 2 and 3 stand at 800 and 1200.
        assert_eq!(posts(&table.guests[0]), (36..=44).collect::<Vec<_>>());
        assert_eq!(posts(&table.guests[1]), (56..=64).collect::<Vec<_>>());
        let server = posts(&table.server);
        assert!((35..=45).chain(55..=65).all(|n| server.contains(&n)));
        assert!(server.len() < 40, "{server:?}");
        for game in &table.guests {
            let world = game.world();
            assert!(world.find_by_name("Post 40 arm").is_some() || posts(game)[0] == 56);
            // Larger than a square, and both are near it.
            assert!(world.find_by_name("Hill").is_some());
            assert!(world.find_by_name("Moon").is_none());
        }
    }
}

#[test]
fn what_changed_is_so_for_whoever_comes_later() {
    let mut table = table("later", bad_line(), "parts 32 reach 100");
    // The second player goes to where the first one has been, who has gone on.
    run(&mut table, 0, -100.0);
    table.until(900, "the first one is there", |table| {
        posts(&table.guests[0]).contains(&20)
    });
    run(&mut table, 0, 0.0);
    tell(&mut table.server, Some(1), "break");
    tell(&mut table.server, Some(1), "take");
    tell(&mut table.server, Some(10 + 2 * 19), "hit");
    table.wait(60);
    let world = |table: &Table, guest: usize, name: &str| {
        table.guests[guest].world().find_by_name(name).is_some()
    };
    assert!(world(&table, 0, "Post 20") && !world(&table, 0, "Post 20 arm"));
    assert!(!world(&table, 0, "Post 21"));
    run(&mut table, 0, 200.0);
    table.until(900, "they are asleep", |table| {
        !posts(&table.server).contains(&19) && !posts(&table.guests[0]).contains(&19)
    });
    run(&mut table, 0, 0.0);
    run(&mut table, 1, -200.0);
    table.until(900, "the second one is there", |table| {
        posts(&table.guests[1]).contains(&20)
    });
    run(&mut table, 1, 0.0);
    table.wait(60);
    assert!(world(&table, 1, "Post 20") && !world(&table, 1, "Post 20 arm"));
    assert!(!world(&table, 1, "Post 21") && world(&table, 1, "Post 22 arm"));
    let hits = |game: &Game| game.world().property(10 + 2 * 19, "hits");
    assert_eq!(hits(&table.guests[1]), Some(ScriptValue::Number(1.0)));
    assert_eq!(hits(&table.server), Some(ScriptValue::Number(1.0)));
}

#[test]
fn a_run_through_the_world_leaves_nothing_behind() {
    let mut table = table("run", bad_line(), "parts 32 reach 100");
    for speed in [150.0, -150.0, 150.0] {
        run(&mut table, 0, speed);
        table.wait(360);
    }
    run(&mut table, 0, 0.0);
    table.wait(120);
    let there = posts(&table.guests[0]);
    let server = posts(&table.server);
    assert!(there.len() <= 13, "{there:?}");
    assert!(there.iter().all(|n| server.contains(n)), "{there:?}");
    assert!(server.len() < 40, "{server:?}");
}

#[test]
fn layers_reach_everybody_with_and_without_parts() {
    for in_parts in [true, false] {
        let world = match in_parts {
            true => "parts 32 reach 100",
            false => "gravity 0 -9.81 0",
        };
        let mut table = table("layers", bad_line(), world);
        tell(&mut table.server, Some(1), "night");
        table.wait(60);
        let late = table.join(3);
        table.all_playing();
        table.wait(60);
        for (n, game) in table.guests.iter().enumerate() {
            let world = game.world();
            assert_eq!(world.layer("night"), Ok(true));
            assert!(world.find_by_name("Moon").is_some(), "{n}");
        }
        assert!(table.guests[0].world().find_by_name("Ghost").is_some());
        // Player 4 is at 1600.
        let far = table.guests[late].world().find_by_name("Ghost").is_none();
        assert_eq!(far, in_parts);
    }
}

/// Reading and checking the next level takes both sides much longer than a connection waits, in
/// the time of this network, which goes by as fast as frames are made. A frame takes two seconds
/// here, so that this holds on a computer that reads fast or makes few frames.
#[test]
fn a_level_that_takes_long_to_read_keeps_the_connection() {
    let folder = Folder::new("net-slow");
    let rules = "function on_player_joined(player)\n\
                 net.set_owner(world.spawn(\"hero\", vector.zero), player)\nend\n";
    folder.write("rules.luau", rules.as_bytes());
    folder.write("large.bin", &vec![7; 96 * 1024 * 1024]);
    let body = "prefab hero\n  node 1 \"Hero\"\n    tags hero\n\
                entity 1 \"Rules\"\n  script rules\n";
    let rules = ("rules", "rules.luau");
    folder.level("second", &[rules, ("large", "large.bin")], body);
    let level = folder.level("first", &[rules], body);
    let net = SimNet::new(7, no_line());
    let smooth = |role| {
        let options = GameOptions {
            smooth: true,
            ..options(role)
        };
        Game::new(Project::open(&level).unwrap(), options).unwrap()
    };
    let mut table = Table {
        server: smooth(host_role(&net, NetSettings::default(), None)),
        guests: vec![smooth(join_role(&net, 12, 1))],
        net,
        level,
        hosts: 0,
        _folder: folder,
    };
    table.all_playing();
    table.server.start_level("second").unwrap();
    let mut waited = [0, 0];
    while table.guests[0].level_name() != "second" {
        for (n, game) in [&table.server, &table.guests[0]].into_iter().enumerate() {
            waited[n] += usize::from(game.notice().as_deref() == Some("Loading..."));
        }
        assert!(!matches!(
            table.guests[0].connection(),
            Connection::Ended(_)
        ));
        table.frame_of(2.0);
    }
    table.all_playing();
    let waited = waited.map(|frames| frames as f64 * 2.0);
    assert!(waited.iter().all(|seconds| *seconds > 15.0), "{waited:?}");
    assert_eq!(table.guests[0].notice(), None);
}

#[test]
fn an_effect_burns_again_for_whoever_comes_back() {
    let post = r#"
        function on_event(name)
            if name == "burn" then fire = effects.play("fire", { on = entity }) end
            if name == "out" then effects.stop(fire) end
        end
    "#;
    let scripts = [("rules", RULES), ("runner", RUNNER), ("post", post)];
    let build = |folder: &Folder| {
        files(folder);
        let mut assets = write_scripts(folder, &scripts);
        assets.extend(FILES.map(|(name, path)| (name.to_owned(), path.to_owned())));
        folder.level("world", &pairs(&assets), &body("parts 32 reach 100"))
    };
    let mut table = Table::build("fires", bad_line(), NetSettings::default(), None, build);
    table.join(1);
    table.join(2);
    table.all_playing();
    table.wait(60);
    // The posts at 800, where the first player is, and at 1200, where the second one stays.
    for post in [40, 60] {
        tell(&mut table.server, Some(10 + 2 * post), "burn");
    }
    table.wait(120);
    let sparks = |table: &Table, guest: usize| count(&table.guests[guest], "sparks");
    assert!(sparks(&table, 0) > 40 && sparks(&table, 1) > 40);
    assert_eq!(table.guests[0].picture().effects.len(), 1);

    // The first player goes to the second one, sees that fire, and leaves it again.
    run(&mut table, 0, 100.0);
    table.until(900, "it burns there too", |table| {
        posts(&table.guests[0]).contains(&60) && sparks(table, 0) > 40
    });
    run(&mut table, 0, 200.0);
    table.until(900, "nothing burns without its post", |table| {
        !posts(&table.guests[0]).contains(&60) && table.guests[0].picture().effects.is_empty()
    });
    run(&mut table, 0, -200.0);
    table.until(900, "it burns again", |table| {
        posts(&table.guests[0]).contains(&60) && sparks(table, 0) > 10
    });
    run(&mut table, 0, 0.0);
    tell(&mut table.server, Some(10 + 2 * 60), "out");
    table.wait(200);
    for guest in &table.guests {
        assert!(guest.picture().effects.is_empty());
    }
}

#[test]
fn a_sound_is_heard_again_by_whoever_comes_back() {
    let post = r#"
        function on_event(name)
            if name == "hum" then
                hum = audio.play("spark", { on = entity, loop = true, volume = 0.5 })
                audio.play("spark", { on = entity, volume = 0.25 })
            end
            if name == "heat" then audio.set_param("heat", 0.75, hum) end
            if name == "away" then entity:destroy() end
        end
    "#;
    let scripts = [("rules", RULES), ("runner", RUNNER), ("post", post)];
    let build = |folder: &Folder| {
        let mut assets = write_scripts(folder, &scripts);
        folder.write("spark.wav", b"no server listens");
        assets.push(("spark".to_owned(), "spark.wav".to_owned()));
        folder.level("world", &pairs(&assets), &body("parts 32 reach 100"))
    };
    let mut table = Table::build("hums", bad_line(), NetSettings::default(), None, build);
    table.join(1);
    table.join(2);
    table.all_playing();
    table.wait(60);
    // What the first player hears: how loud, whether it goes on, and what hangs on it.
    let mut on = std::collections::BTreeMap::new();
    let mut started = Vec::new();
    let mut listen = |table: &mut Table| {
        for command in table.guests[0].take_sounds() {
            match command {
                SoundCommand::Start(handle, voice) => {
                    started.push((voice.volume, voice.at.map(|at| at.x)));
                    if voice.looping {
                        on.insert(handle, voice);
                    }
                }
                SoundCommand::Stop(handle) => {
                    on.remove(&handle);
                }
                _ => {}
            }
        }
        (
            on.values().cloned().collect::<Vec<_>>(),
            std::mem::take(&mut started),
        )
    };
    // The first player is at 800, the post at 1200.
    let post = Some(10 + 2 * 60);
    listen(&mut table);
    tell(&mut table.server, post, "hum");
    table.wait(60);
    tell(&mut table.server, post, "heat");
    table.wait(60);
    let (on, started) = listen(&mut table);
    assert!(on.is_empty(), "{on:?}");
    // The short one is heard at its place, wherever that is.
    assert_eq!(started, [(0.25, Some(1200.0))]);

    run(&mut table, 0, 100.0);
    table.until(900, "the post is there", |table| {
        posts(&table.guests[0]).contains(&60)
    });
    table.wait(2);
    let (on, _) = listen(&mut table);
    assert_eq!(on.len(), 1);
    assert_eq!(on[0].entity, post);
    assert_eq!(on[0].params, [("heat".to_owned(), 0.75)]);

    run(&mut table, 0, 200.0);
    table.until(900, "the post is gone", |table| {
        !posts(&table.guests[0]).contains(&60)
    });
    assert!(
        listen(&mut table).0.is_empty(),
        "nothing hums without its post"
    );
    run(&mut table, 0, -200.0);
    table.until(900, "the post is back", |table| {
        posts(&table.guests[0]).contains(&60)
    });
    run(&mut table, 0, 0.0);
    table.wait(2);
    let (on, _) = listen(&mut table);
    assert_eq!(on.len(), 1);
    assert_eq!(on[0].params, [("heat".to_owned(), 0.75)]);

    // Whoever joins later does not hear what ended with its post.
    tell(&mut table.server, post, "away");
    table.wait(60);
    assert!(listen(&mut table).0.is_empty());
    table.join(3);
    table.all_playing();
    table.wait(120);
    let late = table.guests[2].take_sounds();
    let hums = |command: &SoundCommand| matches!(command, SoundCommand::Start(..));
    assert!(!late.iter().any(hums), "{late:?}");
}
