//! What arrives at whom.

use game_script::GameHost as _;

use super::*;

/// Does something to everything all the time, for ten seconds.
const CHAOS: &str = r#"
local made = {}
function fixed_update()
    if world.time() > 10 then return end
    for _ = 1, 3 do
        local dice = math.random(1, 9)
        if dice <= 2 and #made < 40 then
            local place = vector.create(math.random() * 40 - 20, 1, math.random() * 40 - 20)
            local thing = world.spawn("thing", place, { rotation = vector.create(10, 200, 30) })
            table.insert(made, thing)
        elseif #made > 0 then
            local index = math.random(1, #made)
            local thing = made[index]
            if dice == 3 then
                table.remove(made, index)
                thing:destroy()
            elseif dice == 4 then
                thing.scale = vector.one * (0.5 + math.random())
            elseif dice == 5 then
                thing:set("value", math.random(1, 5))
            elseif dice == 6 then
                thing:set("value", nil)
            elseif dice == 7 then
                thing:set("note", { list = { 1, "two", vector.one }, at = thing.position })
            elseif dice == 8 then
                local players = net.players()
                net.set_owner(thing, if #players == 0 or math.random() < 0.3 then nil else players[math.random(1, #players)])
            else
                thing:set("steps", math.random(1, 100))
            end
        end
    end
end
"#;

const THING: &str = r#"
replicate({ value = "all", note = "all", steps = "owner" })
local settings = parameters({ child = false })
function start()
    if not settings.child then
        entity.velocity = vector.create(math.random() * 6 - 3, 0, math.random() * 6 - 3)
    end
end
function fixed_update()
    if world.time() > 11 then
        if not settings.child then entity.velocity = vector.zero end
    elseif settings.child then
        entity.rotation += vector.create(0, 3, 0)
        if math.random() < 0.001 then entity:destroy() end
    elseif math.random() < 0.01 then
        entity.velocity = vector.create(math.random() * 6 - 3, 0, math.random() * 6 - 3)
    end
end
"#;

const THING_PREFAB: &str = "prefab thing\n  node 1 \"Thing\"\n    collider box 1 1 1 kinematic\n    script thing\n    property value number 3\n    tags thing\n  node 2 \"Arm\"\n    parent 1\n    position 1 0 0\n    script thing\n    param child bool true\n  node 3 \"Hand\"\n    parent 2\n    position 1 0 0\n    light point 3 color 1 1 1 intensity 1\n";

/// Two placed things with children, of which the server takes some away.
const PLACED: &str = "entity 1 \"Chaos\"\n  script chaos\nentity 20 \"Tree\"\n  position 5 0 5\n  script tree\nentity 21 \"Branch\"\n  parent 20\n  position 0 2 0\nentity 22 \"Leaf\"\n  parent 21\n  position 1 0 0\nentity 23 \"Bush\"\n  position 9 0 5\n  script tree\nentity 24 \"Crate\"\n  position 0 4 8\n  collider box 1 1 1 dynamic 20 friction 0.5 bounce 0\n";

const TREE: &str = r#"
replicate({ gone = "all" })
function start()
    task.delay(3, function()
        if entity.name == "Bush" then
            entity:destroy()
        else
            entity:set("gone", true)
            world.find("Branch"):destroy()
        end
    end)
end
"#;

fn chaos(name: &str, line: &str, settings: NetSettings) -> Table {
    let scripts = [
        ("rules", RULES),
        ("hero", HERO),
        ("chaos", CHAOS),
        ("thing", THING),
        ("tree", TREE),
    ];
    let body = format!("{THING_PREFAB}{}", arena(PLACED));
    let line = line.parse().unwrap();
    Table::new(name, line, settings, None, &scripts, &body)
}

/// Everything that scripts share is the same, and nothing else is there.
#[track_caller]
fn same_values(server: &Game, guest: &Game) {
    let me = guest.world().local_player();
    for id in server.world().find_by_tag("thing") {
        for key in ["value", "note"] {
            let (a, b) = (
                server.world().property(id, key),
                guest.world().property(id, key),
            );
            assert_eq!(a, b, "{key} of {id}");
        }
        let secret = guest.world().property(id, "steps");
        if server.world().owner(id) == me {
            assert_eq!(
                secret,
                server.world().property(id, "steps"),
                "steps of {id}"
            );
        } else {
            assert_eq!(secret, None, "steps of {id} are not for {me:?}");
        }
    }
}

#[test]
fn everybody_ends_up_with_the_world_of_the_server() {
    for (name, line) in [
        ("chaos-good", ""),
        ("chaos-bad", "delay=100,jitter=20,loss=5"),
        (
            "chaos-worst",
            "delay=60,jitter=60,loss=20,duplicate=10,reorder=10",
        ),
    ] {
        let mut table = chaos(name, line, NetSettings::default());
        table.join(1);
        table.join(2);
        table.wait(400);
        // Somebody comes in the middle of it, and somebody when all is over.
        table.join(3);
        table.wait(500);
        table.join(4);
        table.wait(300);
        table.all_playing();
        assert!(table.server.world().find_by_tag("thing").len() > 5);
        assert_eq!(table.server.world().find_by_name("Bush"), None);
        assert_eq!(table.server.world().find_by_name("Leaf"), None);
        for guest in &table.guests {
            same_world(&table.server, guest);
            same_values(&table.server, guest);
        }
    }
}

#[test]
fn little_room_makes_it_later_but_not_wrong() {
    let settings = NetSettings {
        bytes_per_second: 6 * 1024,
        snapshots_per_second: 20,
        ..NetSettings::default()
    };
    let mut table = chaos("chaos-narrow", "delay=30,jitter=5,loss=2", settings);
    table.join(1);
    table.wait(600);
    let before = table.server.server_stats().unwrap().bytes_sent;
    table.wait(60);
    let after = table.server.server_stats().unwrap().bytes_sent;
    assert!(after - before < 9 * 1024, "{}", after - before);
    table.wait(400);
    same_world(&table.server, &table.guests[0]);
    same_values(&table.server, &table.guests[0]);
}

const SIGHT: &str = r#"
function on_player_joined(player)
    local hero = world.spawn("hero", vector.create(0, 0.95, 0))
    net.set_owner(hero, player)
    if player == 2 then
        net.set_rules(world.find("Secret"), { visible_to = { 2 } })
        net.set_rules(world.find("Near"), { distance = 30 })
        net.set_rules(world.find("Mine"), { distance = 1 })
        net.set_owner(world.find("Mine"), 2)
        local marks = world.spawn("mark", vector.create(3, 0, 3))
        net.set_rules(marks, { visible_to = { 3 } })
    end
end
function fixed_update()
    local near = world.find("Near")
    -- Away and back again.
    near.position = vector.create(math.abs(15 * world.time() - 60), 0, 0)
end
"#;

#[test]
fn players_get_only_what_is_for_them() {
    let body = format!(
        "prefab mark\n  node 1 \"Mark\"\n    light point 3 color 1 1 1 intensity 1\n{}",
        arena(
            "entity 1 \"Secret\"\n  position 1 0 0\nentity 2 \"Pocket\"\n  parent 1\nentity 3 \"Near\"\n  position 60 0 0\nentity 4 \"Mine\"\n  position 50 0 0\n"
        )
    );
    let scripts = [("rules", SIGHT), ("hero", HERO)];
    let settings = NetSettings::default();
    let line = "delay=20,jitter=5,loss=3".parse().unwrap();
    let mut table = Table::new("sight", line, settings, None, &scripts, &body);
    table.join(1);
    table.join(2);
    table.all_playing();
    let sees = |table: &Table, guest: usize| {
        let world = table.guests[guest].world();
        ["Secret", "Pocket", "Near", "Mine", "Mark"].map(|name| world.find_by_name(name).is_some())
    };
    let near = |table: &Table| {
        let world = &table.server;
        at(world, world.world().find_by_name("Near").unwrap()).x
    };
    table.until(400, "it is near", |table| near(table) < 20.0);
    table.wait(20);
    // Player 2, and then player 3.
    assert_eq!(sees(&table, 0), [true, true, true, true, false]);
    assert_eq!(sees(&table, 1), [false, false, true, false, true]);
    table.until(400, "it is far", |table| near(table) > 34.0);
    table.wait(20);
    assert_eq!(sees(&table, 0), [true, true, false, true, false]);
    assert_eq!(sees(&table, 1), [false, false, false, false, true]);
}

const COUNTER: &str = r#"
replicate({ count = "all" })
function start()
    entity:set("count", 0)
    task.every(0.5, function() entity:set("count", entity:get("count") + 1) end)
end
function on_net_change(key, new, old)
    print(key, new, old)
end
function client_start()
    print("here", net.is_server(), entity:get("count"))
end
"#;

#[test]
fn scripts_hear_of_new_values_once_and_in_order() {
    let scripts = [("rules", RULES), ("hero", HERO), ("counter", COUNTER)];
    let body = arena("entity 1 \"Counter\"\n  script counter\n");
    let settings = NetSettings::default();
    let mut table = Table::new("values", bad_line(), settings, None, &scripts, &body);
    table.wait(100);
    table.join(1);
    let mut heard = Vec::new();
    for _ in 0..400 {
        table.frame();
        heard.extend(table.guests[0].world_mut().take_log());
    }
    let heard: Vec<String> = heard.into_iter().map(|(_, text)| text).collect();
    let new: Vec<&str> = heard
        .iter()
        .map(String::as_str)
        .filter(|t| t.contains(": count"))
        .collect();
    // One before the start and then every single one, because half a second is a long time.
    // The script starts with what the server says, not with what the level says.
    assert!(
        heard[0].contains("here false") && !heard[0].contains("nil"),
        "{heard:?}"
    );
    let first: usize = new[0].split_whitespace().nth(3).unwrap().parse().unwrap();
    assert!((3..12).contains(&first), "{new:?}");
    for (index, text) in new.iter().enumerate().skip(1) {
        let now = first + index;
        assert_eq!(*text, format!("counter.luau #1: count {now} {}", now - 1));
    }
    assert!(new.len() >= 10, "{new:?}");
}
