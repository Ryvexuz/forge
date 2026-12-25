//! Playing together as scripts see it: which hooks run where, replicated values, and calls that
//! come from outside.

mod common;

use common::*;
use game_script::headless::{HeadlessGame, STEP};
use game_script::{
    Audience, Call, CallTarget, Contact, ContactKind, FIRST_LOCAL_ID, GameHost as _, ScriptValue,
    Side,
};
use live_link::level_document::{Body, Components};

const DEDICATED: Side = Side {
    server: true,
    shows: false,
};
const ALONE: Side = Side {
    server: true,
    shows: true,
};
const REMOTE: Side = Side {
    server: false,
    shows: true,
};

fn number(value: f64) -> Option<ScriptValue> {
    Some(ScriptValue::Number(value))
}

fn call(entity: u64, name: &str, args: Vec<Option<ScriptValue>>, from: Option<u32>) -> Call {
    Call {
        entity,
        name: name.to_owned(),
        args,
        from,
        late: 0,
    }
}

/// Makes the game one that only shows what a server decides, for player 2.
fn remote(source: &str) -> HeadlessGame {
    let mut game = single(source);
    let world = game.parts().1;
    world.side = REMOTE;
    world.player = Some(2);
    game
}

fn show(game: &mut HeadlessGame, step: u32) {
    let (scripts, world) = game.parts();
    scripts.client_update(world, (f64::from(step) * STEP, STEP), &[]);
}

const EVERY_HOOK: &str = r#"
function start() print("start") end
function fixed_update() print("fixed_update") end
function frame_update() print("frame_update") end
function on_event(name) print("event " .. name) end
function control() print("control") end
function client_start() print("client_start") world.broadcast("local") end
function on_player_joined(player) print("joined " .. player) end
function on_player_left(player) print("left " .. player) end
"#;

#[test]
fn each_hook_runs_where_it_belongs() {
    // Alone, a computer is server and player at once.
    let mut game = single(EVERY_HOOK);
    steps(&mut game, 1);
    let first = [
        "start",
        "client_start",
        "joined 1",
        "fixed_update",
        "frame_update",
    ];
    assert_eq!(printed(&game), first);
    game.scripts_mut().player_changed(1, false);
    steps(&mut game, 1);
    let second = [
        "control",
        "left 1",
        "event local",
        "fixed_update",
        "frame_update",
    ];
    assert_eq!(printed(&game)[5..], second);

    let mut game = single(EVERY_HOOK);
    let world = game.parts().1;
    (world.side, world.player) = (DEDICATED, None);
    let level = game.level_name().to_owned();
    game.start_level(&level).unwrap();
    let (scripts, world) = game.parts();
    scripts.fixed_update(world, STEP, &[]);
    scripts.fixed_update(world, STEP, &[]);
    assert_eq!(printed(&game), ["start", "fixed_update", "fixed_update"]);

    let mut game = remote(EVERY_HOOK);
    show(&mut game, 1);
    show(&mut game, 2);
    let (scripts, world) = game.parts();
    scripts.control(world, 1, (STEP, STEP), false);
    scripts.control(world, 1, (STEP, STEP), true);
    scripts.frame_update(world, STEP, STEP);
    let expected = ["client_start", "event local", "control", "frame_update"];
    assert_eq!(printed(&game), expected, "nothing is printed in a replay");
    no_faults(&mut game);
}

#[test]
fn what_only_one_computer_has_lives_there() {
    let spark = r#"
function start() print("start") task.delay(0.05, function() print("timer") end) end
function client_start() print("client_start") end
function fixed_update() entity.position += vector.create(1, 0, 0) end
function on_destroy() print("on_destroy", entity.position.x) end
function on_trigger_enter(other) print("met", other.id) end
"#;
    let owner = r#"
function client_start()
    world.spawn("spark", vector.zero, { lifetime = 0.1 })
    shown = world.spawn("plain", vector.zero)
end
function frame_update() if shown and world.time() > 0.08 then shown:destroy() shown = nil end end
"#;
    let expected = ["start", "client_start", "met 1", "timer", "on_destroy 5"];
    let build = || {
        build()
            .script("spark", spark)
            .script("a", owner)
            .prefab("spark", vec![script("spark")])
            .prefab("plain", vec![Components::default()])
            .entity(1, "a")
            .start()
    };
    let met = |game: &HeadlessGame| {
        let spark = game.world().find_by_name("spark 1");
        let contact = |a| Contact {
            a,
            b: 1,
            kind: ContactKind::TriggerEnter,
        };
        spark.into_iter().map(contact).collect::<Vec<_>>()
    };
    for side in [ALONE, REMOTE] {
        let mut game = build();
        game.parts().1.side = side;
        for step in 1..=12 {
            let contacts = if step == 3 { met(&game) } else { Vec::new() };
            let (scripts, world) = game.parts();
            for id in world.grow_old() {
                scripts.destroy(id);
            }
            if side.server {
                scripts.fixed_update(world, STEP, &contacts);
            } else {
                scripts.client_update(world, (f64::from(step) * STEP, STEP), &contacts);
            }
            scripts.frame_update(world, STEP, STEP);
        }
        no_faults(&mut game);
        assert_eq!(printed(&game), expected, "{side:?}");
        assert!(game.world().find_by_name("plain 1").is_none());
    }
}

#[test]
fn a_player_changes_only_what_is_theirs() {
    let source = r#"
local function try(what, run)
    local ok, message = pcall(run)
    print(what, ok or string.match(tostring(message), "`[^\n]*"))
end
function client_start()
    try("set", function() entity:set("a", 1) end)
    try("place", function() entity.position = vector.one end)
    try("destroy", function() entity:destroy() end)
    local spark = world.spawn("spark", vector.zero)
    try("local", function() spark:set("a", 1) spark.position = vector.one spark:destroy() end)
    print(spark.id >= 2 ^ 52)
    task.delay(0, function() print("later") end)
end
function control()
    try("set", function() entity:set("a", 2) entity.position = vector.one end)
    try("spawn", function() world.spawn("spark", vector.zero) end)
    try("task", function() task.delay(1, print) end)
end
"#;
    let expected = [
        "set `entity:set` changes the game, which only the server can do; ask it with `entity:call`",
        "place `position` changes the game, which only the server can do; ask it with `entity:call`",
        "destroy `entity:destroy` changes the game, which only the server can do; ask it with `entity:call`",
        "local true",
        "true",
    ];
    let build = || {
        let spark = script("a");
        build()
            .script("a", "")
            .script("b", source)
            .prefab("spark", vec![spark])
            .entity(1, "b")
            .start()
    };
    // The same mistakes show up for somebody who tries the game alone.
    let mut alone = build();
    steps(&mut alone, 1);
    assert_eq!(printed(&alone), expected);

    let mut game = build();
    game.parts().1.side = REMOTE;
    show(&mut game, 1);
    assert_eq!(printed(&game), expected);
    show(&mut game, 2);
    assert_eq!(printed(&game)[5..], ["later"]);
    assert!(!game.world().exists(FIRST_LOCAL_ID));
    let (scripts, world) = game.parts();
    scripts.control(world, 1, (STEP, STEP), false);
    let control = &printed(&game)[6..];
    assert_eq!(control[0], "set true");
    assert!(
        control[1].contains("ask `net.is_server()` first"),
        "{control:?}"
    );
    assert!(control[2].contains("may run a step again"), "{control:?}");
    no_faults(&mut game);
}

#[test]
fn control_draws_the_same_numbers_everywhere() {
    let source = "function control() print(math.random(1000000), world.time()) end";
    let mut server = single(source);
    let mut client = remote(source);
    steps(&mut server, 1);
    show(&mut client, 40);
    for game in [&mut server, &mut client] {
        let (scripts, world) = game.parts();
        scripts.control(world, 1, (7.0 * STEP, STEP), false);
        scripts.control(world, 1, (8.0 * STEP, STEP), false);
    }
    assert_eq!(printed(&server), printed(&client));
    let two: Vec<_> = printed(&server);
    assert_ne!(two[0], two[1]);
}

#[test]
fn values_that_change_are_announced_to_players() {
    let source = r#"
replicate({ health = "all", ammo = "owner" })
function fixed_update()
    if world.time() > 0.04 then
        entity:set("health", 5)
        entity:set("secret", 1)
    end
end
function on_net_change(key, new, old) print(key, new, old) end
"#;
    let mut game = single(source);
    steps(&mut game, 6);
    assert_eq!(printed(&game), ["health 5 nil"], "once, and not the secret");
    let keys = game
        .scripts()
        .with_replicated(1, |keys| keys.clone())
        .unwrap();
    assert_eq!(keys["health"], Audience::All);
    assert_eq!(keys["ammo"], Audience::Owner);

    let mut game = remote(source);
    show(&mut game, 1);
    let (scripts, world) = game.parts();
    world.set_property(1, "health", number(3.0)).unwrap();
    scripts.value_changed(1, "health".into(), number(4.0));
    show(&mut game, 2);
    assert_eq!(printed(&game), ["health 3 4"]);
}

const DOOR: &str = r#"
calls({
    open = { to = "server", from = "anyone", args = { "number", "string?" }, per_second = 3,
        run = function(from, code, note) print("open", from, code, note) end },
    lock = { to = "server", run = function(from) print("lock", from) end },
    ring = { to = "all", args = { "vector" }, reliable = false,
        run = function(at) print("ring", at) end },
    tell = { to = "player", args = { "string" }, run = function(text) print("told", text) end },
    crash = { to = "server", from = "anyone", args = { "table" },
        run = function(from, list) if list[1] == 1 then while true do end end error("boom") end },
})
function on_event(name, data)
    if name == "do" then entity:call(table.unpack(data)) end
end
"#;

fn order(game: &mut HeadlessGame, words: Vec<ScriptValue>) {
    let event = game_script::Event {
        name: "do".into(),
        data: Some(ScriptValue::List(words)),
        sender: None,
        everywhere: false,
    };
    game.scripts_mut().send_event(Some(1), event);
}

#[test]
fn calls_reach_the_side_they_are_for() {
    let text = |text: &str| ScriptValue::Text(text.to_owned());
    let mut game = single(DOOR);
    steps(&mut game, 1);
    order(&mut game, vec![text("open"), ScriptValue::Number(4.0)]);
    order(
        &mut game,
        vec![text("ring"), ScriptValue::Vec3([1.0, 2.0, 3.0])],
    );
    let player = ScriptValue::Number(2.0);
    order(&mut game, vec![text("tell"), player, text("hi")]);
    steps(&mut game, 2);
    assert_eq!(printed(&game), ["ring 1, 2, 3", "open 1 4 nil"]);
    let sent: Vec<_> = game
        .world()
        .sent
        .iter()
        .map(|s| (s.0.name.as_str(), s.1, s.2))
        .collect();
    let expected = [
        ("ring", CallTarget::All, false),
        ("tell", CallTarget::Player(2), true),
    ];
    assert_eq!(sent, expected);
    no_faults(&mut game);

    let mut game = remote(DOOR);
    show(&mut game, 1);
    order(&mut game, vec![text("open"), ScriptValue::Number(4.0)]);
    show(&mut game, 2);
    let expected = call(1, "open", vec![number(4.0)], Some(2));
    assert_eq!(game.world().sent, [(expected, CallTarget::Server, true)]);
    let ring = call(1, "ring", vec![Some(ScriptValue::Vec3([0.0; 3]))], None);
    game.scripts_mut().receive_call(ring, 12, None).unwrap();
    show(&mut game, 3);
    assert_eq!(printed(&game), ["ring 0, 0, 0"]);
    no_faults(&mut game);
    // Only the owner may lock it, and a player cannot give orders to others.
    order(&mut game, vec![text("lock")]);
    show(&mut game, 4);
    let fault = game.scripts_mut().take_faults().remove(0);
    assert!(
        fault.message.contains("only the owner of entity 1"),
        "{fault}"
    );
}

#[test]
fn calls_from_outside_are_checked() {
    let mut game = single(DOOR);
    steps(&mut game, 1);
    let mut refused = |call: Call, bytes, owner| {
        let result = game.scripts_mut().receive_call(call, bytes, owner);
        result.expect_err("it must be refused")
    };
    let text = |text: &str| Some(ScriptValue::Text(text.to_owned()));
    let nan = ScriptValue::Map([("x".to_owned(), ScriptValue::Number(f64::NAN))].into());
    for (name, args, bytes, reason) in [
        ("shut", vec![], 0, "there is no call `shut`"),
        (
            "ring",
            vec![Some(ScriptValue::Vec3([0.0; 3]))],
            0,
            "goes the other way",
        ),
        ("open", vec![], 0, "needs a number as argument 1"),
        ("open", vec![text("4")], 0, "not a string"),
        ("open", vec![number(f64::INFINITY)], 0, "finite numbers"),
        (
            "open",
            vec![number(1.0), None, None],
            0,
            "takes 2 arguments",
        ),
        ("open", vec![number(1.0)], 1025, "longer than 1024 bytes"),
        ("crash", vec![Some(nan)], 0, "finite numbers"),
        ("lock", vec![], 0, "for its owner only"),
    ] {
        let error = refused(call(1, name, args, Some(3)), bytes, Some(2));
        assert!(error.contains(reason), "{error}");
    }
    assert!(refused(call(7, "open", vec![], Some(3)), 0, None).contains("there is no"));
    let good = |from| call(1, "open", vec![number(1.0), None], Some(from));
    let scripts = game.scripts_mut();
    let fine = |scripts: &mut game_script::ScriptRuntime, from| {
        (0..9)
            .filter(|_| scripts.receive_call(good(from), 9, None).is_ok())
            .count()
    };
    assert_eq!(fine(scripts, 3), 3, "three a second");
    assert_eq!(fine(scripts, 4), 3, "each player has their own limit");
    let owner = call(1, "lock", vec![], Some(2));
    scripts.receive_call(owner, 0, Some(2)).unwrap();
    steps(&mut game, 1);
    assert_eq!(printed(&game).len(), 7);
    steps(&mut game, 25);
    assert_eq!(fine(game.scripts_mut(), 3), 1);
}

#[test]
fn a_player_cannot_stop_a_script_for_the_others() {
    let mut game = single(DOOR);
    steps(&mut game, 1);
    let crash = |first| {
        let list = ScriptValue::List(vec![ScriptValue::Number(first)]);
        call(1, "crash", vec![Some(list)], Some(3))
    };
    let start = std::time::Instant::now();
    for _ in 0..10 {
        // An error, an endless loop, and then no work is left for this player.
        for first in [2.0, 1.0, 1.0, 1.0] {
            let _ = game.scripts_mut().receive_call(crash(first), 9, None);
        }
        let open = call(1, "open", vec![number(1.0)], Some(4));
        let _ = game.scripts_mut().receive_call(open, 9, None);
        steps(&mut game, 1);
    }
    assert!(start.elapsed().as_secs() < 5);
    assert!(game.scripts().is_running(1));
    assert_eq!(printed(&game).len(), 3, "others are still served");
    let faults = game.scripts_mut().take_faults();
    assert!(
        (2..=4).contains(&faults.len()),
        "each is told once: {faults:?}"
    );
}

#[test]
fn declarations_are_checked_when_the_script_loads() {
    for (source, reason) in [
        (
            "replicate({ health = {} })",
            "replicate needs a table such as",
        ),
        ("replicate({ health = 'some' })", "not to \"some\""),
        ("calls({ a = { to = 'server' } })", "call `a`: "),
        (
            "calls({ a = { to = 'moon', run = print } })",
            "`to` must be",
        ),
        (
            "calls({ a = { to = 'all', args = { 'car' }, run = print } })",
            "not `car`",
        ),
        (
            "calls({ a = { to = 'all', rate = 1, run = print } })",
            "no option `rate`",
        ),
        ("function start() replicate({}) end", "belongs at the top"),
        ("function start() entity:call('a') end", "has no call `a`"),
    ] {
        let mut game = single(source);
        steps(&mut game, 1);
        let fault = fault(&mut game);
        assert!(fault.message.contains(reason), "{source}: {fault}");
    }
}

#[test]
fn owners_control_their_things_and_their_children() {
    let source = r#"
function on_player_joined(player)
    net.set_owner(entity, player)
    net.set_rules(entity, { distance = 50, priority = 2, visible_to = { 1 } })
    print(net.owner(entity), net.is_mine(entity), net.is_server(), #net.players(), net.player_name(1))
end
"#;
    let mut components = script("a");
    components.collider = Some(cube(Body::Kinematic));
    let mut game = build()
        .script("a", source)
        .with(1, components, [0.0; 3])
        .start();
    steps(&mut game, 1);
    assert_eq!(printed(&game), ["1 true true 1 Player"]);
    no_faults(&mut game);
}
