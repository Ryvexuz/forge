//! Scripts that call the commands of a program.

use std::collections::BTreeMap;

use game_script::{FaultKind, ScriptLimits, Tool, ToolHost, run_tool, tool_definitions};
use reflect::command::{Command, Commands, Effect, Loose, Nothing};
use reflect::reflect;

reflect! {
    pub enum Shape { Box, RoundBall }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Make {
        #[reflect(help = "What people call it.")]
        name: String,
        shape: Shape,
        #[reflect(default = [0.0, 0.5, 0.0], unit = "m")]
        position: [f64; 3],
        #[reflect(min = 0.0, max = 10.0)]
        size: Option<f64>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Made { id: u64, position: [f64; 3], tags: Vec<String> }
}

#[derive(Default)]
struct Bench {
    made: Vec<(String, [f64; 3])>,
}

fn commands() -> Commands<Bench> {
    let mut all = Commands::default();
    let make = |bench: &mut Bench, what: Make| {
        if what.name == "bad" {
            return Err("nobody wants that".to_owned());
        }
        bench.made.push((what.name, what.position));
        Ok(Made {
            id: bench.made.len() as u64,
            position: what.position,
            tags: vec!["new".to_owned()],
        })
    };
    let help = "Makes a thing.";
    all.add(Command::new(
        "thing.make",
        "Make",
        help,
        Effect::Changes,
        make,
    ));
    let clear = |bench: &mut Bench, _: Nothing| {
        bench.made.clear();
        Ok(Nothing {})
    };
    let help = "Removes everything.";
    all.add(Command::new(
        "thing.clear",
        "Clear",
        help,
        Effect::Changes,
        clear,
    ));
    all
}

struct Host {
    all: Commands<Bench>,
    bench: Bench,
    printed: Vec<String>,
}

impl ToolHost for Host {
    fn call(&mut self, name: &str, inputs: Loose) -> Result<Loose, String> {
        let command = self.all.get(name).map_err(|e| e.to_string())?;
        command
            .run(&mut self.bench, &inputs)
            .map_err(|e| e.to_string())
    }

    fn print(&mut self, line: &str) {
        self.printed.push(line.to_owned());
    }
}

fn run_with(
    sources: &[(&str, &str)],
    limits: ScriptLimits,
    seed: u64,
) -> (Result<Loose, Box<game_script::Fault>>, Host) {
    let mut host = Host {
        all: commands(),
        bench: Bench::default(),
        printed: Vec::new(),
    };
    let own: BTreeMap<String, String> = sources
        .iter()
        .map(|(path, text)| (path.to_string(), text.to_string()))
        .collect();
    let table = commands();
    let descs: Vec<_> = table.iter().map(Command::desc).collect();
    let tool = Tool {
        path: sources[0].0,
        sources: &own,
        arguments: &["one".to_owned(), "two".to_owned()],
        seed,
        limits,
    };
    let done = run_tool(tool, &descs, &mut host);
    (done, host)
}

fn run(text: &str) -> (Result<Loose, Box<game_script::Fault>>, Host) {
    run_with(&[("tools/a.luau", text)], ScriptLimits::default(), 0)
}

#[test]
fn a_script_calls_commands_and_gets_their_answers() {
    let (done, host) = run(r#"
        local made = thing.make({ name = "a", shape = "round_ball", position = vector.create(1, 0.1, 3) })
        assert(made.position.y > 0.09 and made.tags[1] == "new")
        thing.make { name = "b", shape = "box" }
        print("made", made.id, { made.id, name = nil }, { x = 1, y = "z" })
        return { count = command("thing.make@1", { name = "c", shape = "box" }).id, with = arguments }
    "#);
    let two = Loose::List(vec!["one".into(), "two".into()]);
    assert_eq!(
        done.unwrap(),
        Loose::from([("count", 3.0.into()), ("with", two)])
    );
    let expected = [
        ("a", [1.0, 0.1, 3.0]),
        ("b", [0.0, 0.5, 0.0]),
        ("c", [0.0, 0.5, 0.0]),
    ];
    assert_eq!(
        host.bench.made,
        expected.map(|(name, at)| (name.to_owned(), at))
    );
    assert_eq!(host.printed, [r#"made 1 {1} { x = 1, y = "z" }"#]);
}

#[test]
fn a_command_that_is_refused_is_an_error_with_its_line() {
    let (done, _) = run("local x = 1\nthing.make({ name = \"bad\", shape = \"box\" })");
    let fault = done.unwrap_err();
    assert_eq!(
        (fault.kind, fault.line),
        (FaultKind::Error, Some(2)),
        "{fault}"
    );
    assert_eq!(fault.message, "nobody wants that");

    let (done, _) = run("thing.make({ name = \"a\", shape = \"bax\" })");
    let fault = done.unwrap_err();
    assert!(fault.message.contains("`shape` is not `bax`"), "{fault}");

    let (done, _) = run(
        "local ok, why = pcall(thing.make, { name = \"bad\", shape = \"box\" }) return { ok, tostring(why) }",
    );
    let Loose::List(caught) = done.unwrap() else {
        panic!("a list")
    };
    assert_eq!(caught, [false.into(), "nobody wants that".into()]);

    let (done, _) = run("command(\"thing.mak\", {})");
    let fault = done.unwrap_err();
    assert!(
        fault.message.contains("Did you mean `thing.make`"),
        "{fault}"
    );
}

#[test]
fn a_command_that_is_not_there_is_named() {
    for text in ["\nthing.mke({ name = \"a\" })", "\nlocal make = thing.mke"] {
        let fault = run(text).0.unwrap_err();
        assert_eq!((fault.kind, fault.line), (FaultKind::Error, Some(2)));
        let said = "there is no command `thing.mke`. Did you mean `thing.make`?";
        assert!(fault.message.contains(said), "{}", fault.message);
    }
}

#[test]
fn it_has_the_sandbox_and_the_limits_of_game_scripts() {
    for name in [
        "os",
        "io",
        "debug",
        "getfenv",
        "loadstring",
        "_G",
        "world",
        "entity",
        "game",
    ] {
        let (done, _) = run(&format!("return {name} == nil"));
        assert_eq!(done.unwrap(), Loose::Bool(true), "{name}");
    }
    let (done, _) = run("thing.make = print");
    assert!(done.unwrap_err().message.contains("readonly"));

    let (done, _) = run("while true do end");
    assert_eq!(done.unwrap_err().kind, FaultKind::Budget);
    // Catching it does not help.
    let (done, _) = run("while true do pcall(function() while true do end end) end");
    assert_eq!(done.unwrap_err().kind, FaultKind::Budget);
    let (done, host) = run("while true do thing.clear() end");
    assert_eq!(done.unwrap_err().kind, FaultKind::Budget);
    drop(host);
    let (done, _) =
        run("local all = {} for i = 1, 1e5 do all[i] = string.rep(tostring(i), 1000) end");
    assert_eq!(done.unwrap_err().kind, FaultKind::Memory);
}

#[test]
fn modules_and_random_numbers_repeat() {
    let sources = [
        (
            "tools/a.luau",
            "local lib = require('./lib') local other = require('scripts/b') return lib(2) + other.n",
        ),
        (
            "tools/lib.luau",
            "return function(n) return n * 10 + math.random(1000) end",
        ),
        ("scripts/b.luau", "return { n = 0.5 }"),
    ];
    let of = |seed| run_with(&sources, ScriptLimits::default(), seed).0.unwrap();
    assert_eq!(of(1), of(1));
    assert_ne!(of(1), of(2));
    let (done, _) = run("require('../../secret')");
    assert!(
        done.unwrap_err()
            .message
            .contains("leads out of the project")
    );
}

#[test]
fn definitions_say_all_about_the_commands() {
    let all = commands();
    let descs: Vec<_> = all.iter().map(Command::desc).collect();
    let text = tool_definitions(&descs);
    for part in [
        "export type ThingMake = {\n\t-- What people call it.\n\tname: string,\n\tshape: \"box\" | \"round_ball\",\n\t-- In m. Usually 0, 0.5, 0.\n\tposition: (vector | { number })?,\n\t-- From 0 to 10.\n\tsize: number?,\n}",
        "export type ThingMakeAnswer = {\n\tid: number,\n\tposition: vector,\n\ttags: { string },\n}",
        "declare thing: {\n\t-- Removes everything.\n\tclear: () -> (),\n\t-- Makes a thing.\n\tmake: (inputs: ThingMake) -> ThingMakeAnswer,\n}",
    ] {
        assert!(text.contains(part), "{part}\n---\n{text}");
    }
}
