//! The sandbox, limits, fault reports, hot reload, repeatability and the type definitions.

mod common;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use common::{build, fault, no_faults, printed, single, steps};
use game_script::{Fault, FaultKind, ScriptLimits, ScriptValue, TYPE_DEFINITIONS};

#[test]
fn nothing_leads_out_of_the_sandbox() {
    let mut game = single(
        r#"
        function start()
            for _, name in { "io", "os", "debug", "package", "loadstring", "load", "dofile", "loadfile",
                "getfenv", "setfenv", "collectgarbage", "newproxy", "_G" } do
                if (getmetatable(entity) or 1) == nil or _ENV then print("?") end
                assert(not pcall(function() assert(({ })[name] ~= nil) end))
            end
            print(io, os, debug, package, loadstring, load, dofile, getfenv, setfenv, collectgarbage, newproxy, _G)
            print(pcall(function() string.rep = nil end))
            print(pcall(function() world.time = nil end))
            print(pcall(function() getmetatable("").__index = nil end))
            print(pcall(require, "../../etc/passwd"))
            print(pcall(require, "/etc/passwd"))
            print(math.randomseed, tostring(print), tostring({}))
        end"#,
    );
    steps(&mut game, 1);
    no_faults(&mut game);
    let lines = printed(&game);
    assert_eq!(lines[0], ["nil"; 12].join(" "));
    for line in &lines[1..6] {
        assert!(line.starts_with("false "), "{line}");
    }
    assert!(
        lines[4].contains("leads out of the project"),
        "{}",
        lines[4]
    );
    assert_eq!(lines[6], "nil function table");
}

#[test]
fn entities_have_their_own_variables() {
    let source = r#"
        count = 0
        function fixed_update()
            count += entity.id
            shared = (shared or 0) + 1
            print(entity.id, count, shared)
        end"#;
    let mut game = build()
        .script("a", source)
        .entity(1, "a")
        .entity(2, "a")
        .start();
    steps(&mut game, 2);
    no_faults(&mut game);
    assert_eq!(printed(&game), ["1 1 1", "2 2 1", "1 2 2", "2 4 2"]);
}

/// Runs `bad` next to a healthy script and returns the fault. The healthy one must not notice.
fn stopped(bad: &str, limits: ScriptLimits) -> Fault {
    let mut builder = build()
        .script("bad", bad)
        .script(
            "good",
            "local n = 0 function fixed_update() n += 1 print(n) end",
        )
        .entity(1, "bad")
        .entity(2, "good");
    builder.limits = limits;
    let mut game = builder.start();
    steps(&mut game, 5);
    assert_eq!(printed(&game), ["1", "2", "3", "4", "5"], "{bad}");
    assert!(!game.scripts().is_running(1) && game.scripts().is_running(2));
    fault(&mut game)
}

#[test]
fn scripts_that_go_too_far_are_stopped() {
    let mut wrong = Vec::new();
    let small = ScriptLimits {
        memory_per_script: 2 * 1024 * 1024,
        ..ScriptLimits::default()
    };
    for (body, kind, line) in [
        ("while true do end", FaultKind::Budget, 2),
        ("while true do pcall(error) end", FaultKind::Budget, 2),
        (
            "while true do\npcall(function() while true do end end) end",
            FaultKind::Budget,
            3,
        ),
        (
            "local t = {} while true do t[#t + 1] = {} end",
            FaultKind::Memory,
            2,
        ),
        (
            "local s = 'x' while true do s ..= s end",
            FaultKind::Memory,
            2,
        ),
        ("string.rep('x', 1e9)", FaultKind::Memory, 2),
        ("table.create(5e7, 0)", FaultKind::Memory, 2),
        // More entries than Luau allows in any table, whatever the memory.
        ("table.create(1e8, 0)", FaultKind::Error, 2),
        ("buffer.create(1e9)", FaultKind::Memory, 2),
        (
            "local function f() return 1 + f() end f()",
            FaultKind::Memory,
            2,
        ),
        (
            "(('a'):rep(5000)):find(('a*'):rep(8) .. 'b')",
            FaultKind::Budget,
            2,
        ),
        (
            "task.spawn(function() while true do end end)",
            FaultKind::Budget,
            2,
        ),
        (
            "while true do world.find_all('x') end",
            FaultKind::Budget,
            2,
        ),
    ] {
        let fault = stopped(&format!("function start()\n{body}\nend"), small);
        // Without memory left there may be no line, only the hook.
        let place = fault.line == Some(line) || fault.kind == FaultKind::Memory;
        if fault.kind != kind || fault.file != "bad.luau" || fault.line.is_none() || !place {
            wrong.push(format!("{body}: {:?} {fault}", fault.kind));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    // With room for it, endless recursion ends at the depth Luau allows.
    let deep = "local function f() return 1 + f() end\nfunction start() f() end";
    let fault = stopped(deep, ScriptLimits::default());
    assert_eq!(
        (fault.kind, fault.line),
        (FaultKind::Error, Some(1)),
        "{fault}"
    );
    assert!(fault.message.contains("stack overflow"), "{fault}");

    let hurry = ScriptLimits {
        work_per_step: u32::MAX,
        max_call_time: Duration::from_millis(30),
        ..ScriptLimits::default()
    };
    let fault = stopped("function start() while true do end end", hurry);
    assert_eq!(fault.kind, FaultKind::Stalled, "{fault}");
}

/// Scripts for tools may do more, but nothing that a script of a game says gets it there.
#[test]
fn a_game_has_the_small_limits() {
    let game = ScriptLimits::default();
    assert_eq!((game.work_per_step, game.values_at_once), (200_000, 65_536));
    assert_eq!(game.memory_per_script, 16 * 1024 * 1024);
    let tools = ScriptLimits::tools();
    assert_eq!(
        (tools.work_per_step, tools.values_at_once),
        (20_000_000, 1_100_000)
    );

    let long = "function start() for i = 1, 300000 do end end";
    assert_eq!(stopped(long, game).kind, FaultKind::Budget);
    let large = "function start() world.broadcast('all', table.create(70000, 1)) end";
    let refused = stopped(large, game);
    assert!(
        refused.message.contains("at most 65536 values"),
        "{refused}"
    );
    // The same in the folder for tools, which a game can `require` like any other.
    let mut game = build()
        .script(
            "tools/long",
            "return function() for i = 1, 300000 do end end",
        )
        .script(
            "a",
            "local long = require('./tools/long')\nfunction start() long() end",
        )
        .entity(1, "a")
        .start();
    steps(&mut game, 1);
    assert_eq!(fault(&mut game).kind, FaultKind::Budget);
}

#[test]
fn modules_find_each_other_from_their_own_folders() {
    let mut game = build()
        .script(
            "lib/deep/words",
            "return { 'deep', require('../words')[1] }",
        )
        .script("lib/words", "return { 'lib' }")
        .script(
            "lib/all",
            "return { require('./words'), require('./deep/words') }",
        )
        .script("words", "return { 'top' }")
        .script(
            "a",
            "local all = require('./lib/all')\n\
             function start() print(all[1][1], all[2][1], all[2][2], require('./words')[1]) end",
        )
        .entity(1, "a")
        .start();
    steps(&mut game, 1);
    no_faults(&mut game);
    assert_eq!(printed(&game), ["lib deep lib top"]);
}

#[test]
fn faults_say_where() {
    let mut game = build()
        .script("lib", "local lib = {}\nfunction lib.dig(t)\n\treturn t.a.b\nend\nreturn lib")
        .script(
            "a",
            "local lib = require('./lib')\nlocal function helper()\n\tlib.dig({})\nend\nfunction fixed_update()\n\thelper()\nend",
        )
        .entity(7, "a")
        .start();
    steps(&mut game, 3);
    let fault = fault(&mut game);
    assert_eq!(fault.kind, FaultKind::Error);
    assert_eq!((fault.script.as_str(), fault.entity), ("a.luau", Some(7)));
    assert_eq!((fault.file.as_str(), fault.line), ("lib.luau", Some(3)));
    assert_eq!(fault.hook, "fixed_update");
    assert_eq!(fault.message, "attempt to index nil with 'b'");
    let places: Vec<&str> = fault
        .stack
        .iter()
        .map(|line| {
            line.split_once(' ')
                .map_or(line.as_str(), |(place, _)| place)
        })
        .collect();
    assert_eq!(places, ["lib.luau:3", "a.luau:3", "a.luau:6"], "{fault}");

    // The same from a waiting task, and with an error of the game API.
    for body in [
        "nothing()",
        "entity:set(nil, nil)",
        "error('no')",
        "error({})",
    ] {
        let source =
            format!("function start()\ntask.spawn(function()\ntask.wait()\n{body}\nend)\nend");
        let mut game = single(&source);
        steps(&mut game, 3);
        let fault = common::fault(&mut game);
        assert_eq!(
            (fault.line, fault.hook.as_str()),
            (Some(4), "task"),
            "{body}: {fault}"
        );
    }

    let error = game
        .scripts_mut()
        .add_script("broken.luau", "local a = 1\nlocal b = = 2")
        .unwrap_err();
    assert_eq!(
        (error.kind, error.line),
        (FaultKind::Syntax, Some(2)),
        "{error}"
    );
    for path in [
        "../a.luau",
        "/a.luau",
        "a.lua",
        "./a.luau",
        "a//b.luau",
        "c:/a.luau",
        "a\\b.luau",
    ] {
        assert!(game.scripts_mut().add_script(path, "").is_err(), "{path}");
    }
}

#[test]
fn a_thousand_endless_loops_cost_only_a_few_budgets() {
    let mut builder = build().script("a", "function fixed_update() while true do end end");
    for id in 1..=1000 {
        builder = builder.entity(id, "a");
    }
    let mut game = builder.start();
    let begin = Instant::now();
    steps(&mut game, 1);
    assert!(begin.elapsed() < Duration::from_secs(2));
    let faults = game.scripts_mut().take_faults();
    assert_eq!(faults.len(), 4);
    assert!(
        faults[3].message.contains("the other 997 were stopped too"),
        "{}",
        faults[3]
    );
    assert!((1..=1000).all(|id| !game.scripts().is_running(id)));
}

const VERSION_1: &str = r#"
    local lib = require("lib")
    local state = persist({ hits = 0, old = "x", kind = 1 })
    function start() print("start") task.every(0.1, function() print("old timer") end) end
    function fixed_update() state.hits += 1 end
"#;
const VERSION_2: &str = r#"
    local lib = require("lib")
    local state = persist({ hits = 0, kind = "text", new = true })
    function start() print("start again") end
    function on_reload() print("reloaded", state.hits, state.kind, state.new, lib) end
    function fixed_update() state.hits += 10 end
"#;

#[test]
fn hot_reload_keeps_declared_state() {
    let mut game = build()
        .script("lib", "return 'one'")
        .script("a", VERSION_1)
        .script("unrelated", "function start() print('unrelated') end")
        .entity(1, "a")
        .entity(2, "a")
        .entity(3, "unrelated")
        .start();
    steps(&mut game, 3);
    let hits = |game: &game_script::headless::HeadlessGame| match game.scripts().state(1) {
        Some(ScriptValue::Map(state)) => state["hits"].clone(),
        other => panic!("{other:?}"),
    };

    // Versions that do not compile or do not load change nothing.
    let before = game.checksum();
    for broken in ["local", "error('no')", "while true do end"] {
        let (scripts, world) = game.parts();
        scripts.reload_script(world, "a.luau", broken).unwrap_err();
        assert_eq!(game.checksum(), before, "{broken}");
    }
    steps(&mut game, 1);
    assert_eq!(hits(&game), ScriptValue::Number(4.0));

    let (scripts, world) = game.parts();
    let report = scripts.reload_script(world, "a.luau", VERSION_2).unwrap();
    assert_eq!(
        (report.scripts, report.entities),
        (vec!["a.luau".to_owned()], 2)
    );
    assert_eq!(
        report.dropped_state,
        BTreeSet::from(["kind".to_owned(), "old".to_owned()])
    );
    steps(&mut game, 30);
    assert_eq!(hits(&game), ScriptValue::Number(304.0));

    // A changed module reloads the scripts that use it.
    let (scripts, world) = game.parts();
    let report = scripts
        .reload_script(world, "lib.luau", "return 'two'")
        .unwrap();
    assert_eq!(report.scripts, ["a.luau"]);
    no_faults(&mut game);
    let expected = [
        "start",
        "start",
        "unrelated",
        "reloaded 4 text true one",
        "reloaded 4 text true one",
        "reloaded 304 text true two",
        "reloaded 304 text true two",
    ];
    assert_eq!(printed(&game), expected);
}

#[test]
fn a_reload_repairs_stopped_scripts() {
    let mut game = build()
        .script("a", "local s = persist({ n = 0 }) function fixed_update() s.n += 1 if s.n == 3 then error('x') end end")
        .script("b", "require('missing') function start() print('b runs') end")
        .entity(1, "a")
        .entity(2, "b")
        .start();
    steps(&mut game, 5);
    assert_eq!(game.scripts_mut().take_faults().len(), 2);
    let state = ScriptValue::Map([("n".to_owned(), ScriptValue::Number(3.0))].into());
    assert_eq!(game.scripts().state(1), Some(state));

    let (scripts, world) = game.parts();
    let fixed = "local s = persist({ n = 0 }) function fixed_update() print(s.n) end";
    scripts.reload_script(world, "a.luau", fixed).unwrap();
    scripts
        .reload_script(world, "missing.luau", "return 1")
        .unwrap();
    steps(&mut game, 1);
    no_faults(&mut game);
    assert_eq!(printed(&game), ["b runs", "3"]);
}

#[test]
fn the_same_seed_gives_the_same_game() {
    let source = r#"
        local state = persist({ sum = 0, words = {} })
        function start()
            task.every(0.05, function() state.sum += math.random(100) end)
        end
        function fixed_update()
            entity.position += vector.create(math.random(), 0, math.random(-3, 3))
            if math.random(10) == 1 then world.broadcast("n", math.random()) end
        end
        function frame_update() local _ = math.random() end
        function on_event(_, n) state.words["k" .. #tostring(n)] = n end
    "#;
    let run = |seed: u64, extra_frames: usize| {
        let mut builder = build().script("a", source);
        for id in 1..=20 {
            builder = builder.entity(id, "a");
        }
        builder.seed = seed;
        let mut game = builder.start();
        let mut sums = Vec::new();
        for _ in 0..200 {
            steps(&mut game, 1);
            for _ in 0..extra_frames {
                let (scripts, world) = game.parts();
                scripts.frame_update(world, 0.01, 0.01);
            }
            sums.push(game.checksum());
        }
        no_faults(&mut game);
        sums
    };
    let first = run(5, 0);
    assert_eq!(first, run(5, 0));
    assert_eq!(first, run(5, 2), "the number of frames changed the game");
    assert_ne!(first, run(6, 0));
    assert_eq!(first.iter().collect::<BTreeSet<_>>().len(), first.len());
}

/// Names of the entries in a `declare name: {` block or of the members of `Entity`.
fn members(block: &str) -> BTreeSet<String> {
    let mut lines = TYPE_DEFINITIONS.lines();
    lines.find(|line| line.starts_with(block)).unwrap();
    lines
        .take_while(|line| *line != "}" && *line != "end")
        .filter_map(|line| line.strip_prefix('\t'))
        .filter(|line| !line.starts_with(['\t', '-', ')']))
        .map(|line| {
            let line = line.strip_prefix("function ").unwrap_or(line);
            let end = line.find([':', '(']).unwrap();
            line[..end].to_owned()
        })
        .collect()
}

#[test]
fn type_definitions_match_the_api() {
    let mut check = String::from("function start()\n");
    for name in [
        "world", "audio", "effects", "decals", "input", "ui", "save", "text", "game", "net", "nav",
        "task",
    ] {
        check += &format!("for key in {name} do print(\"{name}.\" .. key) end\n");
    }
    for member in members("declare extern type Entity") {
        check += &format!("local _ = entity.{member}\n");
    }
    for function in [
        "parameters",
        "persist",
        "replicate",
        "calls",
        "require",
        "print",
        "warn",
    ] {
        check += &format!("assert(type({function}) == 'function')\n");
    }
    check += "end";
    let mut game = single(&check);
    steps(&mut game, 1);
    no_faults(&mut game);
    let found: BTreeSet<String> = printed(&game).into_iter().map(str::to_owned).collect();
    let mut expected = BTreeSet::new();
    for name in [
        "world", "audio", "effects", "decals", "input", "ui", "save", "text", "game", "net", "nav",
        "task",
    ] {
        let entries = members(&format!("declare {name}: {{"));
        expected.extend(entries.iter().map(|entry| format!("{name}.{entry}")));
    }
    assert_eq!(found, expected);
}
