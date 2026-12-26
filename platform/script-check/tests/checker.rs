//! What the checker says about scripts, through its public functions only.

use script_check::{Checker, Completion, CompletionKind, Place, Problem, Severity};

/// A checker with some scripts, and the place that `|` marks in one of them.
fn with(scripts: &[(&str, &str)]) -> (Checker, String, Place) {
    let mut checker = Checker::new().unwrap();
    let mut marked = (scripts[0].0.to_owned(), Place::default());
    for (name, text) in scripts {
        if let Some((before, _)) = text.split_once('|') {
            let line = before.matches('\n').count() as u32;
            let column = before.len() - before.rfind('\n').map_or(0, |at| at + 1);
            marked = ((*name).to_owned(), Place::new(line, column as u32));
        }
        checker.set(name, Some(&text.replacen('|', "", 1)));
    }
    (checker, marked.0, marked.1)
}

const STRICT: &str = "{ \"languageMode\": \"strict\" }";

/// What a project hears that wants to know everything.
fn problems(text: &str) -> Vec<Problem> {
    let (mut checker, name, _) = with(&[("a.luau", text)]);
    checker.set_settings("", Some(STRICT)).unwrap();
    checker.check_all().remove(&name).unwrap()
}

/// What a script hears that says nothing about it.
fn usual(text: &str) -> Vec<Problem> {
    let (mut checker, name, _) = with(&[("a.luau", text)]);
    checker.check_all().remove(&name).unwrap()
}

fn completions(scripts: &[(&str, &str)]) -> Vec<Completion> {
    let (mut checker, name, at) = with(scripts);
    checker.complete(&name, at).list
}

fn named<'a>(list: &'a [Completion], label: &str) -> &'a Completion {
    let found = list.iter().find(|entry| entry.label == label);
    found.unwrap_or_else(|| {
        let all: Vec<_> = list.iter().map(|entry| &entry.label).collect();
        panic!("no `{label}` in {all:?}")
    })
}

#[test]
fn a_right_script_has_no_problems() {
    let text = "
local speed = parameters({ metres = 4, target = entity })
local state = persist({ open = false })
function fixed_update(dt)
	local ahead = entity.position + entity.forward * dt * speed.metres
	local hit = world.raycast(entity.position, ahead, 10, entity)
	if hit and hit.entity:has_tag('door') then
		state.open = true
		hit.entity:send('open', { by = entity })
	end
end
function on_event(name, data, sender)
	if name == 'close' then
		state.open = false
		print(data, sender and sender.name)
	end
end
";
    assert_eq!(problems(text), []);
}

#[test]
fn mistakes_are_found_where_they_are() {
    let found = problems("function fixed_update(dt)\n\tentity.postion = entity.position\nend");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].severity, Severity::Type);
    assert_eq!(found[0].range.start, Place::new(1, 1));
    assert!(found[0].text.contains("postion"), "{found:?}");

    let found =
        problems("local hit = world.raycast(entity.position, entity.forward, 'far')\nprint(hit)");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].range.start, Place::new(0, 59));

    // The place may be a wall that nothing is behind.
    let found = problems(
        "local hit = world.raycast(entity.position, entity.forward, 5)\nprint(hit.entity)",
    );
    assert_eq!(found.len(), 1, "{found:?}");

    let found = problems("function start()\n\tlocal x = \nend");
    assert!(
        found.iter().any(|p| p.severity == Severity::Syntax),
        "{found:?}"
    );
}

#[test]
fn scripts_without_types_hear_only_of_what_is_certain() {
    let mistakes = [
        (
            "entity.postion = entity.position",
            "`entity` (Entity) has no `postion`. Did you mean `position`?",
        ),
        (
            "print(entity.nmae)",
            "`entity` (Entity) has no `nmae`. Did you mean `name`?",
        ),
        (
            "world.rycast()",
            "`world` has no `rycast`. Did you mean `raycast`?",
        ),
        (
            "print(math.flor(2))",
            "`math` has no `flor`. Did you mean `floor`?",
        ),
        (
            "wrold.find('a')",
            "Nothing is called `wrold` here. Did you mean `world`?",
        ),
        (
            "speed = 5",
            "There is no variable `speed` yet. `local speed` makes one",
        ),
        (
            "local e: Entty = entity\nprint(e)",
            "There is no type `Entty` here. Did you mean `Entity`?",
        ),
        (
            "local far: number = 'far'\nprint(far)",
            "Expected this to be 'number', but got 'string'",
        ),
        (
            "world.raycast(entity.position, entity.forward, 'far')",
            "Expected this to be 'number', but got 'string'",
        ),
        (
            "entity.position = 5",
            "Expected this to be 'vector', but got 'number'",
        ),
        (
            "entity:has_tag()",
            "Argument count mismatch. Function expects 2 arguments, but only 1 is specified",
        ),
        ("entity.name()", "Cannot call a value of type string"),
        (
            "local x = require('./gone')\nprint(x)",
            "Unknown require: gone.luau",
        ),
    ];
    for (text, says) in mistakes {
        let found = usual(&format!("function start()\n{text}\nend"));
        let said: Vec<_> = found.iter().map(|problem| problem.text.as_str()).collect();
        assert_eq!(said, [says], "{text}");
    }
    // All of this works, but not every type is known.
    let right = "
local target = nil
local near = {}
local function follow(who, options)
	target = who
	near[who.id] = options and options.speed or 3
	near.last = who.position + options.offset
	return target.position * near[who.id]
end
function on_trigger_enter(other)
	print(follow(other, { offset = entity.forward }))
	print(target.name, near.last.x, world.find('door').position)
	local hit = world.raycast(entity.position, entity.forward, 5)
	print(hit.entity:get('health') - 1)
end";
    assert_eq!(usual(right), []);
    assert_ne!(usual(&format!("--!strict\n{right}")), []);
    assert_ne!(problems(right), []);
    assert_eq!(
        problems(&format!("-- About this.\n--!nonstrict\n{right}")),
        []
    );
    assert_eq!(usual("--!nocheck\nentity.postion = 1"), []);
}

#[test]
fn hooks_have_the_types_of_the_script_api() {
    let found = problems("function on_trigger_enter(other)\n\tprint(other.nmae)\nend");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(
        problems(
            "function on_event(name, data, from)\n\tprint(name:upper(), data.any, from and from.name)\nend"
        ),
        []
    );
    assert_eq!(
        problems("function fixed_update(dt: number)\n\tprint(dt)\nend"),
        []
    );
    assert_eq!(
        problems(
            "function on_event(name: string, data: { by: Entity }, from: Entity?)\n\tprint(name, data, from)\nend"
        ),
        []
    );
    let found = problems("function start()\n\tmath = nil\nend");
    assert!(
        found
            .iter()
            .any(|p| p.code == "BuiltinGlobalWrite" || p.severity == Severity::Type),
        "{found:?}"
    );
    let found = problems("function fixed_update(dt: string)\n\tprint(dt)\nend");
    assert_eq!(found.len(), 1, "{found:?}");
}

#[test]
fn lints_warn_and_unused_names_are_told_apart() {
    let found = problems("local unused = 1\nfor i = 5, 1 do print(i) end");
    let of = |code: &str| found.iter().find(|p| p.code == code).unwrap();
    assert_eq!(of("LocalUnused").severity, Severity::Unused);
    assert_eq!(of("ForRange").severity, Severity::Warning);
    assert_eq!(found.len(), 2, "{found:?}");
    assert_eq!(problems("--!nolint LocalUnused\nlocal unused = 1"), []);
    // The mind of a character calls functions by their names. No hook has this one.
    assert_eq!(problems("function catch()\nend"), []);
    let wrong = problems("function on_triger_enter()\nend");
    assert_eq!(wrong[0].code, "FunctionUnused");
}

#[test]
fn what_scripts_cannot_reach_is_unknown() {
    for name in [
        "os",
        "debug",
        "loadstring",
        "_G",
        "getfenv",
        "math.randomseed",
    ] {
        let found = problems(&format!("print({name})"));
        assert!(
            found.iter().any(|p| p.severity == Severity::Type),
            "{name}: {found:?}"
        );
    }
}

#[test]
fn modules_are_found_as_the_game_finds_them() {
    let module = "-- Counts.\nlocal M = {}\n-- One more.\nfunction M.add(n: number): number\n\treturn n + 1\nend\nreturn M";
    let (mut checker, ..) = with(&[
        (
            "scripts/a.luau",
            "local m = require('./lib/m')\nprint(m.add('x'))",
        ),
        (
            "scripts/b.luau",
            "local m = require('scripts/lib/m')\nprint(m.add(1))",
        ),
        (
            "scripts/c.luau",
            "local m = require('./lib/gone')\nprint(m)",
        ),
        ("scripts/d.luau", "local m = require('../../m')\nprint(m)"),
        ("scripts/lib/m.luau", module),
    ]);
    let found = checker.check_all();
    assert_eq!(found["scripts/a.luau"].len(), 1, "{found:?}");
    assert_eq!(found["scripts/b.luau"], []);
    assert!(
        found["scripts/c.luau"][0]
            .text
            .contains("scripts/lib/gone.luau"),
        "{found:?}"
    );
    assert_eq!(found["scripts/d.luau"].len(), 1, "{found:?}");

    // Only what depends on a change is checked again.
    let other = module
        .replace("n: number", "n: string")
        .replace("return n + 1", "return #n");
    checker.set("scripts/lib/m.luau", Some(&other));
    let found = checker.check_all();
    let again: Vec<_> = found.keys().map(String::as_str).collect();
    assert_eq!(
        again,
        ["scripts/a.luau", "scripts/b.luau", "scripts/lib/m.luau"]
    );
    assert_eq!(found["scripts/a.luau"], []);
    assert_eq!(found["scripts/b.luau"].len(), 1);

    // The missing one appears, and another goes away.
    checker.set("scripts/lib/gone.luau", Some("return 1"));
    assert_eq!(checker.check_all()["scripts/c.luau"], []);
    checker.set("scripts/lib/m.luau", None);
    let found = checker.check_all();
    assert_eq!(found["scripts/a.luau"].len(), 1, "{found:?}");
    assert!(!found.contains_key("scripts/lib/m.luau"));
}

#[test]
fn settings_of_folders_count() {
    let (mut checker, name, _) = with(&[("scripts/a.luau", "local x: number = 'no'\nlocal y = 1")]);
    assert_eq!(checker.check_all()[&name].len(), 3);
    checker
        .set_settings(
            "",
            Some("{ \"languageMode\": \"nocheck\", \"lint\": { \"LocalUnused\": false } }"),
        )
        .unwrap();
    assert_eq!(checker.check_all()[&name], []);
    checker.set_settings("scripts/", Some(STRICT)).unwrap();
    assert_eq!(checker.check_all()[&name].len(), 1);
    assert!(checker.set_settings("", Some("{ nonsense")).is_err());
}

#[test]
fn entities_and_tables_complete() {
    let list = completions(&[("a.luau", "function start()\n\tentity:wal|\nend")]);
    let walk = named(&list, "walk_to");
    assert_eq!(walk.kind, CompletionKind::Function);
    assert!(walk.detail.starts_with("walk_to(target: "), "{walk:?}");
    assert!(walk.documentation.starts_with("Walkers only."), "{walk:?}");
    assert_eq!((walk.insert.as_str(), walk.back), ("walk_to()", 1));

    let list = completions(&[("a.luau", "print(entity.|)")]);
    assert_eq!(named(&list, "position").detail, "vector");
    assert_eq!(
        named(&list, "position").documentation,
        "World space, metres."
    );

    let list = completions(&[("a.luau", "local time = world.|")]);
    assert!(
        named(&list, "raycast")
            .documentation
            .starts_with("The nearest solid thing.")
    );
}

#[test]
fn names_keywords_texts_and_types_complete() {
    let text = "local distance = 3\n-- How fast.\nlocal function pace(x: number) return x end\nlocal y = |";
    let list = completions(&[("a.luau", text)]);
    assert_eq!(named(&list, "distance").detail, "number");
    assert_eq!(named(&list, "pace").documentation, "How fast.");
    assert_eq!(
        named(&list, "math").documentation,
        "Numbers and what can be done with them."
    );
    assert_eq!(named(&list, "world").kind, CompletionKind::Name);
    assert_eq!(named(&list, "function").kind, CompletionKind::Keyword);

    let list = completions(&[("a.luau", "game.set_quality('|')")]);
    named(&list, "medium");
    let list = completions(&[("a.luau", "local e: Ent|")]);
    assert_eq!(named(&list, "Entity").kind, CompletionKind::Type);
    let list = completions(&[("a.luau", "local x = math.fl|")]);
    assert_eq!(
        named(&list, "floor").documentation,
        "The next whole number down."
    );
}

#[test]
fn hooks_and_modules_complete() {
    let list = completions(&[("a.luau", "function start()\nend\nfunction fix|")]);
    let hook = named(&list, "fixed_update");
    assert_eq!(hook.insert, "fixed_update(dt: number)\n\t\nend");
    assert!(!list.iter().any(|entry| entry.label == "start"));

    let list = completions(&[
        ("scripts/a.luau", "local m = require(\"./l|"),
        ("scripts/lib/m.luau", "-- Counts.\nreturn {}"),
        ("scripts/b.luau", "print(1)"),
    ]);
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0].insert, "./lib/m");
    assert_eq!(list[0].documentation, "Counts.");
}

#[test]
fn hover_says_type_and_comment() {
    let hover = |text: &str| {
        let (mut checker, name, at) = with(&[("a.luau", text)]);
        checker.hover(&name, at)
    };
    let found = hover("local hit = world.ray|cast(entity.position, entity.forward, 5)").unwrap();
    assert!(
        found
            .text
            .starts_with("function world.raycast(origin: vector, direction: vector"),
        "{found:?}"
    );
    assert!(found.documentation.contains("Skips `ignore`"));
    assert_eq!(found.range.start, Place::new(0, 18));

    let found = hover("-- Metres.\nlocal far = 5\nprint(fa|r)").unwrap();
    assert_eq!(
        (found.text.as_str(), found.documentation.as_str()),
        ("local far: number", "Metres.")
    );
    let found = hover("function on_trigger_enter(ot|her)\n\tprint(other)\nend").unwrap();
    assert_eq!(found.text, "local other: Entity");
    let found = hover("function on_trigger_enter(other)\n\tprint(ot|her.position)\nend").unwrap();
    assert_eq!(found.text, "local other: Entity");
    let found = hover("local x = math.fl|oor(1)").unwrap();
    assert_eq!(found.documentation, "The next whole number down.");
    let found = hover("entity:walk_to(entity, { spe|ed = 3 })").unwrap();
    assert!(found.text.starts_with("field speed: number"), "{found:?}");
    assert!(hover("local x = |  1").is_none());
}

#[test]
fn calls_show_their_parameters() {
    let help = |text: &str| {
        let (mut checker, name, at) = with(&[("a.luau", text)]);
        checker.signature(&name, at)
    };
    let part = |text: &str| {
        let help = help(text)?;
        let way = &help.ways[0];
        let (start, end) = way.parameters[way.active?];
        Some(way.text[start..end].to_owned())
    };
    assert_eq!(part("world.raycast(|)").unwrap(), "origin: vector");
    assert_eq!(
        part("world.raycast(entity.position, |)").unwrap(),
        "direction: vector"
    );
    assert_eq!(
        part("world.raycast(vector.create(1, 2, 3), |").unwrap(),
        "direction: vector"
    );
    assert_eq!(part("entity:has_tag(|").unwrap(), "tag: string");
    assert_eq!(part("print(1, 2, |)").unwrap(), "...");
    let whole = help("world.find(|)").unwrap();
    assert_eq!(whole.ways[0].text, "world.find(name: string): Entity?");
    assert!(whole.documentation.starts_with("The entity with this name"));
    assert_eq!(help("task.spawn(function()\n\tlocal x = |\nend)"), None);
    assert_eq!(help("local function f(|)\nend"), None);
    assert_eq!(help("world.find('a')|"), None);
}

#[test]
fn definitions_are_found_across_files() {
    let module = "local M = {}\nfunction M.add(n: number)\n\treturn n\nend\nM.step = 2\nexport type Pair = { left: number }\nreturn M";
    let go = |text: &str| {
        let (mut checker, name, at) = with(&[("s/a.luau", text), ("s/m.luau", module)]);
        let found = checker.definition(&name, at)?;
        Some((
            found.script.unwrap_or("API".into()),
            found.range.start.line,
            found.range.start.column,
        ))
    };
    let at = |script: &str, line, column| Some((script.to_owned(), line, column));
    assert_eq!(
        go("local m = require('./m')\nm.ad|d(1)"),
        at("s/m.luau", 1, 11)
    );
    assert_eq!(
        go("local m = require('./m')\nprint(m.st|ep)"),
        at("s/m.luau", 4, 2)
    );
    assert_eq!(go("local m = require('./|m')"), at("s/m.luau", 0, 0));
    assert_eq!(
        go("local m = require('./m')\nlocal p: m.Pa|ir = { left = 1 }"),
        at("s/m.luau", 5, 12)
    );
    assert_eq!(
        go("local m = require('./m')\nlocal p: m.Pair = { left = 1 }\nprint(p.le|ft)"),
        at("s/m.luau", 5, 21)
    );
    assert_eq!(
        go("local a = 1\nlocal function f()\n\treturn |a\nend"),
        at("s/a.luau", 0, 6)
    );
    assert_eq!(go("function help() end\nhel|p()"), at("s/a.luau", 0, 9));
    let (script, line, _) = go("wor|ld.find('a')").unwrap();
    let api = game_script::TYPE_DEFINITIONS.lines().nth(line as usize);
    assert_eq!((script.as_str(), api), ("API", Some("declare world: {")));
    let (_, line, _) = go("world.fi|nd('a')").unwrap();
    let api = game_script::TYPE_DEFINITIONS
        .lines()
        .nth(line as usize)
        .unwrap();
    assert!(api.contains("find: (name: string)"), "{api}");
}

#[test]
fn uses_are_found_in_all_scripts() {
    let module = "local M = {}\nfunction M.ad|d(n: number)\n\treturn n\nend\nreturn M";
    let (mut checker, name, at) = with(&[
        (
            "s/a.luau",
            "local m = require('./m')\nm.add(1)\nlocal t = { add = 1 }\nprint(t.add, m.add)",
        ),
        ("s/m.luau", module),
    ]);
    let found = checker.uses(&name, at);
    let lines: Vec<_> = found
        .iter()
        .map(|(name, range)| (name.as_str(), range.start.line, range.start.column))
        .collect();
    assert_eq!(
        lines,
        [("s/a.luau", 1, 2), ("s/a.luau", 3, 15), ("s/m.luau", 1, 11)]
    );
}

#[test]
fn local_names_are_renamed_or_the_reason_is_given() {
    let rename = |text: &str, to: &str| {
        let (mut checker, name, at) = with(&[("a.luau", text)]);
        let clean = text.replacen('|', "", 1);
        checker.rename(&name, at, to).map(|places| {
            let mut lines: Vec<String> = clean.lines().map(str::to_owned).collect();
            for range in places.iter().rev() {
                let (start, end) = (range.start.column as usize, range.end.column as usize);
                lines[range.start.line as usize].replace_range(start..end, to);
            }
            lines.join("\n")
        })
    };
    let text = "local a = 1\nlocal function f(b)\n\tlocal a = b\n\treturn a\nend\nprint(|a, f(a))";
    assert_eq!(
        rename(text, "first").unwrap(),
        "local first = 1\nlocal function f(b)\n\tlocal a = b\n\treturn a\nend\nprint(first, f(first))"
    );
    // It would hide the other one.
    assert!(rename("local a = 1\nlocal b = 2\nprint(|a, b)", "b").is_err());
    assert!(
        rename(
            "local a = 1\nlocal function f(x)\n\treturn |a + x\nend",
            "x"
        )
        .is_err()
    );
    assert!(rename("local |a = 1", "end").is_err());
    assert!(rename("local |a = 1", "2x").is_err());
    assert!(rename("local x = wor|ld", "earth").is_err());
    assert_eq!(
        rename("function he|lp() end\nhelp()", "aid").unwrap(),
        "function aid() end\naid()"
    );
}
