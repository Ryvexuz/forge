//! Scripts that stand still: where, what can be seen of them, and that the game does not notice.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use game_script::debug::{Breakpoint, Debugger, Go, Shown, Stop};
use game_script::headless::HeadlessGame;

mod common;

use common::{Builder, build, no_faults, printed, steps};

fn at(line: u32) -> Breakpoint {
    Breakpoint {
        line,
        ..Breakpoint::default()
    }
}

fn when(line: u32, condition: &str) -> Breakpoint {
    Breakpoint {
        line,
        condition: Some(condition.to_owned()),
        ..Breakpoint::default()
    }
}

/// A game, and what `look` wrote down at each stop. After that it goes on as `way` says, and at the
/// end of that without stepping.
struct Watched {
    game: HeadlessGame,
    debugger: Rc<Debugger>,
    seen: Rc<RefCell<Vec<String>>>,
}

fn watch(
    builder: Builder,
    breakpoints: &[(&str, Vec<Breakpoint>)],
    way: &[Go],
    look: impl Fn(&mut Stop<'_>) -> String + 'static,
) -> Watched {
    let debugger = Rc::new(Debugger::default());
    for (file, list) in breakpoints {
        debugger.set_breakpoints(file, list.clone());
    }
    let seen = Rc::new(RefCell::new(Vec::new()));
    let (notes, way) = (seen.clone(), way.to_vec());
    debugger.on_stop(move |stop| {
        let text = look(stop);
        notes.borrow_mut().push(text);
        let count = notes.borrow().len();
        way.get(count - 1).copied().unwrap_or(Go::On)
    });
    let mut game = builder.start();
    game.scripts_mut().set_debugger(debugger.clone());
    Watched {
        game,
        debugger,
        seen,
    }
}

impl Watched {
    fn run(&mut self, count: usize) -> Vec<String> {
        steps(&mut self.game, count);
        self.seen.take()
    }
}

fn place(stop: &mut Stop<'_>) -> String {
    let frame = &stop.frames()[0];
    format!("{}:{}", frame.file, frame.line)
}

fn list(all: &[Shown]) -> String {
    let one = |shown: &Shown| format!("{}={}", shown.name, shown.text);
    all.iter().map(one).collect::<Vec<_>>().join(" ")
}

fn value(stop: &mut Stop<'_>, text: &str) -> String {
    let frame = stop.frames().remove(0);
    match stop.evaluate(&frame, text) {
        Ok(shown) => shown.text,
        Err(problem) => format!("! {problem}"),
    }
}

const COUNT: &str = "\
local total = 0
local function add(n)
	local twice = n * 2
	total += twice
	return total
end

function fixed_update(dt)
	local a = add(1)
	local b = add(a)
	print(a, b)
end
";

fn count() -> Builder {
    build().script("a", COUNT).entity(1, "a")
}

#[test]
fn a_breakpoint_stops_in_its_line_each_time() {
    let source = COUNT.replace("\tprint", "\t-- Both of them.\n\tprint");
    let game = build().script("a", &source).entity(1, "a");
    let mut watched = watch(game, &[("a.luau", vec![at(4)])], &[], place);
    assert_eq!(watched.run(2), ["a.luau:4"; 4]);
    assert_eq!(printed(&watched.game), ["2 6", "8 24"]);
    // They can be changed while the game runs. A line without code stands for the next one.
    watched.debugger.set_breakpoints("a.luau", vec![at(11)]);
    assert_eq!(watched.run(1), ["a.luau:12"]);
    watched.debugger.set_breakpoints("a.luau", Vec::new());
    assert_eq!(watched.run(1), [""; 0]);
    watched.debugger.set_breakpoints("a.luau", vec![at(12)]);
    watched.debugger.let_go();
    assert_eq!(watched.run(1), [""; 0]);
    no_faults(&mut watched.game);
}

#[test]
fn a_condition_decides() {
    let stops = vec![when(4, "n > 1 and total < 8")];
    let mut watched = watch(count(), &[("a.luau", stops)], &[], |stop| value(stop, "n"));
    assert_eq!(watched.run(3), ["2"]);
    let why = |stop: &mut Stop<'_>| format!("{:?}", stop.why());
    let mut watched = watch(count(), &[("a.luau", vec![when(4, "n.x.y")])], &[], why);
    let seen = watched.run(1);
    assert!(
        seen[0].starts_with("Condition(\"attempt to index number"),
        "{seen:?}"
    );
    let mut watched = watch(count(), &[("a.luau", vec![when(4, "n >")])], &[], why);
    assert!(watched.run(1)[0].starts_with("Condition("));
    no_faults(&mut watched.game);
}

#[test]
fn a_text_of_the_languages_shows_its_key_and_values() {
    let source = "\
function fixed_update(dt)
	local found = text.get(\"chest.found\", { count = 3, what = text.get(\"item.coin\") })
	print(#found > 0)
end
";
    let game = build().script("a", source).entity(1, "a");
    let look = |stop: &mut Stop<'_>| value(stop, "found");
    let mut watched = watch(game, &[("a.luau", vec![at(3)])], &[], look);
    let seen = watched.run(1);
    assert_eq!(seen, ["\"‹chest.found count=3 what=‹item.coin››\""]);
    no_faults(&mut watched.game);
}

#[test]
fn stepping_goes_over_into_and_out() {
    let first = |way: &[Go]| {
        let mut watched = watch(count(), &[("a.luau", vec![at(9)])], way, place);
        let seen = watched.run(1);
        no_faults(&mut watched.game);
        let lines = seen
            .iter()
            .map(|at| at.rsplit_once(':').unwrap().1.to_owned());
        lines.collect::<Vec<_>>().join(" ")
    };
    use Go::{Into, On, Out, Over};
    assert_eq!(first(&[On]), "9");
    assert_eq!(first(&[Over, Over]), "9 10 11");
    // Past the end of a function nothing is left to step through.
    assert_eq!(first(&[Over, Over, Over, Over, Over]), "9 10 11 12");
    assert_eq!(first(&[Into, Over, Over, Over]), "9 3 4 5 10");
    assert_eq!(first(&[Into, Out]), "9 3 10");
    assert_eq!(first(&[Out]), "9");
}

#[test]
fn everything_that_the_function_knows_can_be_seen() {
    let source = "\
local settings = { speed = 2.5, names = { \"a\", \"b\" }, [true] = vector.create(1, 2, 3) }
score = 7
function helper() end
function fixed_update(dt)
	local text, none = \"say\" .. settings.names[1], nil
	local text = 3
	do local gone = 1 end
	local function inner(what)
		return what, settings, text
	end
	inner(entity)
end
";
    let mut watched = watch(
        build().script("a", source).entity(1, "a"),
        &[("a.luau", vec![at(9)])],
        &[],
        |stop| {
            let frames = stop.frames();
            let names: Vec<_> = frames
                .iter()
                .map(|frame| frame.function.as_deref())
                .collect();
            assert_eq!(names, [Some("inner"), Some("fixed_update")]);
            assert_eq!((stop.entity(), stop.name().as_str()), (1, "E1"));

            let locals = stop.locals(&frames[0]);
            assert_eq!(list(&locals), "what=Entity(1, E1)");
            let entity = stop.inside(locals[0].inside.unwrap());
            let fields = list(&entity);
            assert!(
                fields.contains("id=1") && fields.contains("name=\"E1\""),
                "{fields}"
            );
            assert!(fields.contains("position=0, 0, 0"), "{fields}");

            let outer = stop.outer(&frames[0]);
            assert_eq!(list(&outer), "settings=3 entries text=3");
            let inside = stop.inside(outer[0].inside.unwrap());
            assert_eq!(list(&inside), "[true]=1, 2, 3 names=2 entries speed=2.5");
            let names = stop.inside(inside[1].inside.unwrap());
            assert_eq!(list(&names), "[1]=\"a\" [2]=\"b\"");

            // The caller, where one name hides another and what is over is gone.
            let locals = list(&stop.locals(&frames[1]));
            assert!(locals.starts_with("dt=0.01"), "{locals}");
            assert!(locals.contains("none=nil text=3"), "{locals}");
            assert!(
                !locals.contains("gone") && !locals.contains("say"),
                "{locals}"
            );

            let globals = list(&stop.globals(&frames[0]));
            assert!(
                globals.contains("score=7") && !globals.contains("helper"),
                "{globals}"
            );

            assert_eq!(stop.evaluate(&frames[1], "none").unwrap().text, "nil");
            let mut value = |text| value(stop, text);
            assert_eq!(value("settings.speed * 2 -- a comment"), "5");
            assert_eq!(value("what.name .. text"), "\"E13\"");
            assert_eq!(value("math.max(score, 3)"), "7");
            assert!(value("nothing").starts_with("! nothing is called `nothing`"));
            assert!(value("nothing.x").starts_with("! attempt to index nil"));
            assert!(value("1 +").starts_with("! "));
            assert!(value("error('no')").starts_with("! "));
            // It is let go when it does not end.
            let endless = value("(function() while true do end end)()");
            assert!(endless.starts_with("! the script did"), "{endless}");
            "looked".to_owned()
        },
    );
    assert_eq!(watched.run(1), ["looked"]);
    no_faults(&mut watched.game);
}

#[test]
fn modules_and_tasks_stop_too() {
    let module = "local m = {}\nfunction m.half(x)\n\treturn x / 2\nend\nreturn m\n";
    let source = "\
local m = require(\"./m\")
function start()
	task.spawn(function()
		local x = m.half(4)
		task.wait(0.05)
		x += 1
		print(x)
	end)
end
function fixed_update()
	local other = 1
end
";
    let game = || {
        build()
            .script("a", source)
            .script("m", module)
            .entity(1, "a")
    };
    let stack = |stop: &mut Stop<'_>| {
        let frames = stop.frames();
        let places = frames
            .iter()
            .map(|frame| format!("{}:{}", frame.file, frame.line));
        places.collect::<Vec<_>>().join(" ")
    };
    let mut watched = watch(game(), &[("m.luau", vec![at(1), at(3)])], &[], stack);
    assert_eq!(watched.run(2), ["m.luau:1 a.luau:1", "m.luau:3 a.luau:4"]);

    // Stepping over a pause ends where the task goes on, whatever else has run meanwhile.
    let way = [Go::Over, Go::Over, Go::Over];
    let mut watched = watch(game(), &[("a.luau", vec![at(4)])], &way, stack);
    assert_eq!(watched.run(1), ["a.luau:4", "a.luau:5"]);
    assert_eq!(watched.run(8), ["a.luau:6", "a.luau:7", "a.luau:8"]);
    assert_eq!(printed(&watched.game), ["3"]);
    no_faults(&mut watched.game);
}

#[test]
fn errors_stop_where_they_happen() {
    let source = "\
local function deep(t)
	local here = #t + 5
	return t.x.y
end
function start()
	pcall(deep, {})
	task.spawn(function()
		local mine = #tostring(1)
		deep({})
	end)
end
";
    let run = |source: &str, stop: bool| {
        let builder = build().script("a", source).entity(1, "a");
        let mut watched = watch(builder, &[], &[Go::Over], |stop| {
            let frames = stop.frames();
            let last = frames.last().unwrap().clone();
            let (first, last) = (stop.locals(&frames[0]), stop.locals(&last));
            format!("{:?} {} | {}", stop.why(), list(&first), list(&last))
        });
        watched.debugger.stop_at_errors(stop);
        let seen = watched.run(2);
        (seen, watched.game.scripts_mut().take_faults())
    };
    let (seen, faults) = run(source, true);
    assert_eq!(seen.len(), 1, "{seen:?}");
    let expected = "Error(\"a.luau:3: attempt to index nil with 'y'\") t=empty here=5 | mine=1";
    assert_eq!(seen[0], expected);
    let (none, same) = run(source, false);
    assert_eq!(none, [""; 0]);
    // The report is the same as without anybody who looks.
    assert_eq!((faults.len(), &faults), (1, &same));

    let hook = source
        .replace("task.spawn(function()", "do")
        .replace("end)", "end");
    let (seen, faults) = run(&hook, true);
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(seen[0].contains("here=5 | mine=1"), "{seen:?}");
    assert_eq!(faults, run(&hook, false).1);

    // Even a script that does not end can be looked at.
    let (seen, faults) = run(
        "function start()\n\tlocal i = 0\n\twhile true do i += 1 end\nend",
        true,
    );
    assert!(
        seen[0].contains("units of work") && seen[0].contains("i="),
        "{seen:?}"
    );
    assert_eq!(faults.len(), 1);
}

#[test]
fn the_game_is_the_same_with_somebody_who_looks() {
    let source = "\
local list = {}
function fixed_update(dt)
	table.insert(list, math.random())
	entity.position += vector.create(list[#list], 0, dt)
	if #list > 50 then list = {} end
end
";
    let builder = || {
        let mut builder = build().script("a", source).entity(1, "a").entity(2, "a");
        // Standing still takes longer than a call may.
        builder.limits.max_call_time = Duration::from_millis(30);
        builder
    };
    let sums = |game: &mut HeadlessGame| {
        let mut sums = Vec::new();
        for _ in 0..60 {
            steps(game, 1);
            sums.push(game.checksum());
        }
        no_faults(game);
        sums
    };
    let mut plain = builder().start();
    let mut watched = watch(
        builder(),
        &[("a.luau", vec![at(4)])],
        &[Go::Over; 20],
        |stop| {
            if stop.frames()[0].line == 4 && value(stop, "#list") == "7" {
                std::thread::sleep(Duration::from_millis(60));
            }
            value(stop, "math.random()")
        },
    );
    assert_eq!(sums(&mut plain), sums(&mut watched.game));
    assert!(watched.seen.borrow().len() >= 120);
}

#[test]
fn a_script_that_is_loaded_again_keeps_its_breakpoints() {
    let mut watched = watch(count(), &[("a.luau", vec![at(11)])], &[], place);
    assert_eq!(watched.run(1), ["a.luau:11"]);
    let (scripts, world) = watched.game.parts();
    scripts
        .reload_script(world, "a.luau", &format!("{COUNT}\n"))
        .unwrap();
    assert_eq!(watched.run(1), ["a.luau:11"]);
}

#[test]
fn breakpoints_write_and_wait_instead_of_stopping() {
    let writes = Breakpoint {
        log: Some("now {total} `and` {n + 1}".to_owned()),
        ..at(4)
    };
    let mut watched = watch(count(), &[("a.luau", vec![writes.clone()])], &[], place);
    assert_eq!(watched.run(1), [""; 0]);
    let said = printed(&watched.game);
    assert_eq!(
        said[..2],
        ["now 0 `and` 2".to_owned(), "now 2 `and` 3".to_owned()]
    );
    assert_eq!(watched.debugger.passes("a.luau", 4), 2);

    // The third pass is the first one that counts, and those with a wrong condition never do.
    let waits = Breakpoint {
        skip: 2,
        ..when(4, "n > 0")
    };
    let mut watched = watch(count(), &[("a.luau", vec![waits.clone()])], &[], |stop| {
        value(stop, "total")
    });
    assert_eq!(watched.run(2), ["6", "8"]);
    // It goes on counting while others change, and begins again when it changes itself.
    watched
        .debugger
        .set_breakpoints("a.luau", vec![waits.clone(), at(11)]);
    assert_eq!(watched.debugger.passes("a.luau", 4), 4);
    let off = Breakpoint { off: true, ..waits };
    watched.debugger.set_breakpoints("a.luau", vec![off]);
    assert_eq!(watched.debugger.passes("a.luau", 4), 0);
    assert_eq!(watched.run(2), [""; 0]);

    let wrong = Breakpoint {
        log: Some("{n.x.y}".to_owned()),
        ..at(4)
    };
    let why = |stop: &mut Stop<'_>| format!("{:?}", stop.why());
    let mut watched = watch(count(), &[("a.luau", vec![wrong])], &[], why);
    assert!(watched.run(1)[0].starts_with("Condition("));
    no_faults(&mut watched.game);
}

#[test]
fn a_pause_stops_wherever_a_script_runs_next() {
    let game = count().script("b", COUNT).entity(2, "b");
    let mut watched = watch(game, &[], &[Go::Over], |stop| {
        format!("{} {:?}", place(stop), stop.why())
    });
    assert_eq!(watched.run(1), [""; 0]);
    watched.debugger.pause();
    assert_eq!(watched.run(1), ["a.luau:9 Pause", "a.luau:10 Step"]);
    assert_eq!(watched.run(2), [""; 0]);
    // Scripts that are loaded later belong to it as well.
    let mut watched = watch(count(), &[], &[], place);
    watched.debugger.pause();
    assert_eq!(watched.run(1), ["a.luau:1"]);
    no_faults(&mut watched.game);
}

#[test]
fn values_can_be_changed() {
    let source = "\
local settings = { speed = 2, [1] = \"a\", deep = table.freeze({ on = true }) }
score = 7
function fixed_update(dt)
	local text, count = \"say\", 1
	count += 1
	local function inner(what)
		what = what
		return what, text, count
	end
	local own, seen = inner(1)
	assert(table.isfrozen(settings.deep))
	print(own, seen, text, count, settings.speed, settings[1], settings.deep.on, score, entity.position)
end
";
    let mut watched = watch(
        build().script("a", source).entity(1, "a"),
        &[("a.luau", vec![at(7)])],
        &[],
        |stop| {
            let frames = stop.frames();
            let find = |all: &[Shown], name: &str| {
                let one = all.iter().find(|shown| shown.name == name);
                one.unwrap_or_else(|| panic!("no {name} in {}", list(all)))
                    .clone()
            };
            let put = |stop: &mut Stop<'_>, what: &Shown, text: &str| {
                stop.set(&frames[0], what.slot.unwrap(), text)
            };
            let what = find(&stop.locals(&frames[0]), "what");
            assert_eq!(what.code().unwrap(), "1");
            put(stop, &what, "what + 41").unwrap();
            let problem = put(stop, &what, "nothing.x").unwrap_err();
            assert!(problem.starts_with("attempt to index nil"), "{problem}");
            let text = find(&stop.outer(&frames[0]), "text");
            assert_eq!(text.code().unwrap(), "\"say\"");
            put(stop, &text, "text .. '!'").unwrap();
            let count = find(&stop.outer(&frames[0]), "count");
            put(stop, &count, "count * 10").unwrap();

            let settings = find(&stop.outer(&frames[1]), "settings");
            assert_eq!(settings.code(), None);
            let inside = stop.inside(settings.inside.unwrap());
            put(stop, &find(&inside, "speed"), "3").unwrap();
            put(stop, &find(&inside, "[1]"), "\"b\"").unwrap();
            let deep = stop.inside(find(&inside, "deep").inside.unwrap());
            put(stop, &find(&deep, "on"), "false").unwrap();
            let score = find(&stop.globals(&frames[0]), "score");
            put(stop, &score, "8").unwrap();

            let entity = stop.evaluate(&frames[0], "entity").unwrap();
            assert_eq!(entity.slot, None, "an expression is kept nowhere");
            let fields = stop.inside(entity.inside.unwrap());
            let position = find(&fields, "position");
            assert_eq!(position.code().unwrap(), "vector.create(0, 0, 0)");
            put(stop, &position, "vector.create(1, 2, 3)").unwrap();
            assert!(put(stop, &find(&fields, "id"), "5").is_err());
            assert_eq!(value(stop, "what"), "42");
            "looked".to_owned()
        },
    );
    assert_eq!(watched.run(1), ["looked"]);
    // Each function has its own copy of what never changes in the code, such as `text`.
    let said = "42 say! say 20 3 b false 8 1, 2, 3";
    assert_eq!(printed(&watched.game), [said]);
    no_faults(&mut watched.game);
}
