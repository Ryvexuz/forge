//! The level editor without a window: an agent that talks to it, and scripts from the command line.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use agent_api::JsonValue;
use agent_api::mcp::json_obj;
use agent_api::mcp_server::{Server, line};
use game_runtime::world::{Game, GameOptions, Project};
use game_script::GameHost as _;
use live_link::level_document::{Content, Entity, LevelDocument};
use studio::agents::Agent;
use studio::headless::Headless;
use studio::template::Template;

struct Folder(PathBuf);

impl Folder {
    /// A new folder with a new project in `game`.
    fn new(name: &str) -> Self {
        let id = std::process::id();
        let path = std::env::temp_dir().join(format!("forge-agents-{name}-{id}"));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        let folder = Self(path.canonicalize().unwrap());
        Template::FirstLevel.make(&folder.game()).unwrap();
        folder
    }

    fn game(&self) -> PathBuf {
        self.0.join("game")
    }

    fn file(&self, path: &str) -> PathBuf {
        self.game().join(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn json(text: &str) -> JsonValue {
    foundation::json::parse_json(text).unwrap()
}

struct Talk {
    server: Server<Agent>,
}

impl Talk {
    fn new(level: &Path, looks_only: bool) -> Self {
        let agent = Agent::new(Headless::open(level).unwrap(), looks_only);
        let mut talk = Self {
            server: Server::new(agent),
        };
        let about = talk.ask("initialize", json("{}"));
        let about = about.get("instructions").and_then(JsonValue::as_str);
        assert!(about.unwrap().contains("level.save"));
        talk
    }

    fn ask(&mut self, method: &str, inputs: JsonValue) -> JsonValue {
        let request = json_obj(vec![
            ("jsonrpc", JsonValue::String("2.0".to_owned())),
            ("id", json("1")),
            ("method", JsonValue::String(method.to_owned())),
            ("params", inputs),
        ]);
        let answer = self.server.answer(&line(&request)).unwrap();
        let answer = json(&answer);
        let result = answer.get("result");
        result.unwrap_or_else(|| panic!("{answer:?}")).clone()
    }

    /// What a tool answers: whether it failed, its words, and how many pictures there are.
    fn call(&mut self, tool: &str, inputs: &str) -> (bool, String, Vec<String>) {
        let name = JsonValue::String(tool.to_owned());
        let inputs = json_obj(vec![("name", name), ("arguments", json(inputs))]);
        let answer = self.ask("tools/call", inputs);
        let failed = answer.get("isError") == Some(&JsonValue::Bool(true));
        let (mut words, mut pictures) = (String::new(), Vec::new());
        for part in answer.get("content").and_then(JsonValue::as_array).unwrap() {
            let has = |name| part.get(name).and_then(JsonValue::as_str);
            words += has("text").unwrap_or_default();
            pictures.extend(has("data").map(str::to_owned));
        }
        (failed, words, pictures)
    }

    fn works(&mut self, tool: &str, inputs: &str) -> String {
        let (failed, words, _) = self.call(tool, inputs);
        assert!(!failed, "{tool} {inputs}: {words}");
        words
    }

    fn fails(&mut self, tool: &str, inputs: &str, why: &str) {
        let (failed, words, _) = self.call(tool, inputs);
        assert!(failed, "{tool} {inputs}: {words}");
        assert!(words.contains(why), "{words}");
    }

    fn tools(&mut self) -> Vec<String> {
        let all = self.ask("tools/list", json("{}"));
        let all = all.get("tools").and_then(JsonValue::as_array).unwrap();
        let name = |tool: &JsonValue| tool.get("name").and_then(JsonValue::as_str).unwrap().into();
        all.iter().map(name).collect()
    }
}

#[test]
fn an_agent_finds_commands_and_changes_the_level_with_them() {
    let folder = Folder::new("talk");
    let level = folder.file("levels/main.bslevel");
    let before = std::fs::read(&level).unwrap();
    let mut talk = Talk::new(&level, false);
    assert_eq!(talk.tools(), ["commands", "run", "script", "look", "play"]);

    let all = talk.works("commands", "{}");
    assert!(all.contains("object.create@1 – "), "{all}");
    // Nobody is at the screen to answer.
    assert!(!all.contains("ask."), "{all}");
    let few = talk.works("commands", r#"{"find": "Undo"}"#);
    assert!(
        few.contains("level.undo") && !few.contains("object.create"),
        "{few}"
    );
    let one = talk.works("commands", r#"{"names": ["object.create"]}"#);
    assert!(one.contains("light"), "{one}");

    let made = talk.works(
        "run",
        r#"{"command": "object.create", "inputs": {"name": "Lamp", "at": [1, 2, 3], "light": {"range": 5}}}"#,
    );
    assert!(made.starts_with("{\"id\":"), "{made}");
    let chosen = r#"{"command": "object.list", "inputs": {"name": "Lamp"}}"#;
    let listed = talk.works("run", chosen);
    assert!(listed.contains("Lamp"), "{listed}");
    talk.works("run", r#"{"command": "level.undo"}"#);
    let unsaved = |talk: &mut Talk| talk.server.tools.level.unsaved();
    assert!(!unsaved(&mut talk));

    // Many at once are one step.
    let script = "for i = 1, 3 do object.create({ name = `Lamp {i}` }) end print('made') return 3";
    let script = line(&json_obj(vec![(
        "text",
        JsonValue::String(script.to_owned()),
    )]));
    let answer = talk.works("script", &script);
    assert!(answer.contains("made") && answer.contains('3'), "{answer}");
    talk.works("run", r#"{"command": "level.undo"}"#);
    assert!(!unsaved(&mut talk));

    // Only saving writes.
    assert_eq!(std::fs::read(&level).unwrap(), before);
    talk.works(
        "run",
        r#"{"command": "level.rename", "inputs": {"name": "By an Agent"}}"#,
    );
    talk.works("run", r#"{"command": "level.save"}"#);
    let saved = std::fs::read_to_string(&level).unwrap();
    assert!(saved.contains("By an Agent"));
}

#[test]
fn an_agent_gets_reasons_and_stays_in_the_project() {
    let folder = Folder::new("bounds");
    std::fs::write(folder.0.join("secret.luau"), "return 1").unwrap();
    let mut talk = Talk::new(&folder.game(), false);
    let secret = folder.0.join("secret.luau");
    // As it is written in JSON.
    let secret = secret.display().to_string().replace('\\', "\\\\");
    talk.fails("run", r#"{"command": "object.creat"}"#, "unknown: ");
    talk.fails(
        "run",
        r#"{"command": "ask.command"}"#,
        "cannot be used from here",
    );
    talk.fails(
        "run",
        r#"{"command": "object.create", "inputs": {"nam": "Lamp"}}"#,
        "nam",
    );
    talk.fails(
        "run",
        r#"{"command": "level.undo", "picture_": true}"#,
        "picture_",
    );
    talk.fails("look", r#"{"width": 100000}"#, "width");
    for path in ["../secret.luau", &secret] {
        let inputs = format!(r#"{{"path": "{path}"}}"#);
        talk.fails("script", &inputs, "tools/");
        for command in [
            "file.add",
            "file.create",
            "file.remove",
            "level.save_as",
            "level.open",
        ] {
            let inputs = format!(r#"{{"command": "{command}", "inputs": {{"path": "{path}"}}}}"#);
            assert!(talk.call("run", &inputs).0, "{command} {path}");
        }
    }
    talk.fails(
        "script",
        r#"{"text": "return io.open('/etc/hosts')"}"#,
        "failed: ",
    );
    talk.fails("script", r#"{"text": "while true do end"}"#, "failed: ");
    let outside = std::fs::read_dir(&folder.0).unwrap().count();
    assert_eq!(outside, 2);
    assert!(!talk.server.tools.level.unsaved());
}

#[test]
fn an_agent_that_only_looks_changes_nothing() {
    let folder = Folder::new("looks");
    let mut talk = Talk::new(&folder.game(), true);
    assert_eq!(talk.tools(), ["commands", "run", "look", "play"]);
    let all = talk.works("commands", "{}");
    assert!(
        all.contains("object.list") && !all.contains("object.create"),
        "{all}"
    );
    talk.works("run", r#"{"command": "object.list"}"#);
    for command in ["object.create", "level.save", "script.run", "level.undo"] {
        let inputs = format!(r#"{{"command": "{command}"}}"#);
        talk.fails("run", &inputs, "cannot be used from here");
    }
    assert!(!talk.server.tools.level.unsaved());
}

/// Text as an input of a tool.
fn quoted(text: &str) -> String {
    line(&JsonValue::String(text.to_owned()))
}

#[test]
fn an_agent_plays_what_it_made() {
    let folder = Folder::new("play");
    let mut talk = Talk::new(&folder.game(), false);
    let walks =
        "show Player\nnote Player x\nhold d\nwait 60\nlet go d\nexpect Player x > noted + 1";
    let doing = quoted(walks);
    let doing = format!(r#"{{ "doing": {doing}, "keep": "rehearsals/walk.txt" }}"#);
    let said = talk.works("play", &doing);
    assert!(
        said.contains("steps=60") && said.contains("walk.txt"),
        "{said}"
    );
    let kept = std::fs::read_to_string(folder.game().join("rehearsals/walk.txt")).unwrap();
    assert_eq!(kept.trim_end(), walks);
    // What did not go as it should is told and not kept.
    let lost = r#"{ "doing": "wait 5\nexpect won", "keep": "rehearsals/no.txt" }"#;
    let said = talk.works("play", lost);
    assert!(said.contains("ended early: line 2, step 5"), "{said}");
    assert!(!folder.game().join("rehearsals/no.txt").exists());
    let out = r#"{ "doing": "wait 5", "keep": "../walk.txt" }"#;
    talk.fails("play", out, "rehearsals/");
    let out = r#"{ "doing": "wait 5", "keep": "rehearsals/../../walk.txt" }"#;
    talk.fails("play", out, "..");
    let mut looks = Talk::new(&folder.game(), true);
    looks.works("play", r#"{ "doing": "wait 5" }"#);
    let out = r#"{ "doing": "wait 5", "keep": "rehearsals/walk.txt" }"#;
    looks.fails("play", out, "keep");
}

/// With `STUDIO_PICTURES` set to a folder, the picture is kept there.
#[test]
fn an_agent_sees_what_it_made() {
    let folder = Folder::new("picture");
    let mut talk = Talk::new(&folder.file("levels/camp.bslevel"), false);
    let inputs = r#"{"path": "tools/camp.luau", "picture": true}"#;
    let (failed, words, pictures) = talk.call("script", inputs);
    assert!(!failed, "{words}");
    assert!(!words.contains("There is no picture"), "{words}");
    let [camp] = &pictures[..] else {
        panic!("{} pictures", pictures.len());
    };
    let (_, _, sky) = talk.call("look", r#"{"from": [0, 50, 0], "at": [0, 90, 1]}"#);
    let (_, _, same) = talk.call("look", r#"{"from": [0, 50, 0], "at": [0, 90, 1]}"#);
    // Another view is another picture, and the same view the same.
    assert_ne!(*camp, sky[0]);
    assert_eq!(sky, same);
    // The same place through a longer lens, and then as usual again.
    let at_camp = |more: &str| format!(r#"{{"from": [9, 6, 9], "at": [0, 1, 0]{more}}}"#);
    let (_, _, usual) = talk.call("look", &at_camp(""));
    let (failed, words, long) = talk.call("look", &at_camp(r#", "fov": 15"#));
    assert!(!failed, "{words}");
    let (_, _, again) = talk.call("look", &at_camp(""));
    assert_ne!(usual, long);
    assert_eq!(usual, again);
    talk.fails("look", &at_camp(r#", "fov": 400"#), "fov");
    let (failed, _, small) = talk.call("look", r#"{"whole": true, "width": 320, "height": 200}"#);
    assert!(!failed && small[0].len() < camp.len());

    // A model that is made again looks like that at once.
    let near = r#"{"from": [205, 3, 6], "at": [200, 1.5, 0], "width": 320, "height": 200}"#;
    let make = |form: &str| {
        let parts = format!(r#"[{{"form": "{form}", "size": [2, 2, 2], "at": [0, 1, 0]}}]"#);
        let inputs = format!(r#"{{"path": "models/thing", "replace": true, "parts": {parts}}}"#);
        format!(r#"{{"command": "model.make", "inputs": {inputs}}}"#)
    };
    talk.works("run", &make("box"));
    let thing = r#"{"command": "object.create", "inputs": {"name": "Thing", "at": [200, 0, 0],
        "model": {"file": "models/thing.glb"}}}"#;
    talk.works("run", thing);
    let (_, _, before) = talk.call("look", near);
    talk.works("run", &make("cylinder"));
    let (_, _, after) = talk.call("look", near);
    assert_ne!(before, after);
    // One thing that cannot be shown is said, and the rest shows.
    let light = r#"{"command": "object.create", "inputs": {"light": {"kind": "directional"}}}"#;
    talk.works("run", light);
    let (failed, words, pictures) = talk.call("look", near);
    assert!(!failed && pictures.len() == 1, "{words}");
    assert!(words.contains("only one directional light"), "{words}");
    talk.works("run", r#"{"command": "level.undo"}"#);

    if let Some(to) = std::env::var_os("STUDIO_PICTURES") {
        std::fs::create_dir_all(&to).unwrap();
        for (name, look) in [
            ("camp-whole.png", r#"{"whole": true}"#),
            ("camp.png", r#"{"from": [9, 5, 14], "at": [0, 1, 0]}"#),
        ] {
            talk.works("look", look);
            let (image, _) = talk.server.tools.level.picture([1280, 800]).unwrap();
            let file = Path::new(&to).join(name);
            std::fs::write(file, image.encode_png().unwrap()).unwrap();
        }
    }
}

fn forge(folder: &Folder, arguments: &[&str]) -> Output {
    let mut forge = Command::new(env!("CARGO_BIN_EXE_forge-studio"));
    // There is no screen it could open a window on.
    forge.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
    forge.current_dir(folder.game()).args(arguments);
    forge.stdin(Stdio::null()).output().unwrap()
}

#[test]
fn a_script_without_a_window_makes_a_level_that_the_game_plays() {
    let folder = Folder::new("command");
    let camp = std::fs::read_to_string(folder.file("tools/camp.luau")).unwrap();
    let saves = format!(
        "{camp}\nlevel.save()\nreturn level.play({{ seconds = 2 }}).errors[1] or 'plays'\n"
    );
    std::fs::write(folder.file("tools/build.luau"), saves).unwrap();
    let level = folder.file("levels/camp.bslevel");

    // Without saving there is no file, and somebody is told.
    let done = forge(
        &folder,
        &["--script", "tools/camp.luau", "levels/camp.bslevel"],
    );
    let said = String::from_utf8_lossy(&done.stderr);
    assert!(done.status.success(), "{said}");
    assert!(said.contains("level.save()"), "{said}");
    assert!(!level.exists());

    let arguments = ["--script", "tools/build.luau", "levels/camp.bslevel", "12"];
    let done = forge(&folder, &arguments);
    let said = String::from_utf8_lossy(&done.stderr);
    assert!(done.status.success(), "{said}");
    assert_eq!(said, "");
    let printed = String::from_utf8_lossy(&done.stdout);
    assert!(printed.contains("walls of 12 m"), "{printed}");
    assert!(printed.ends_with("\"plays\"\n"), "{printed}");

    let made = LevelDocument::load_from_path(&level).unwrap();
    // The lamps are copies of a prefab, one on each corner.
    let copies = |e: &&Entity| matches!(e.content, Content::Instance(_));
    assert_eq!(made.entities.values().filter(copies).count(), 4);
    let ground = made.terrain.unwrap();
    assert_eq!((ground.layers.len(), ground.plants.len()), (2, 1));

    let project = Project::open(&level).unwrap();
    let mut game = Game::new(project, GameOptions::default()).unwrap();
    for _ in 0..120 {
        game.frame(1.0 / 60.0).unwrap();
        assert!(game.take_faults().is_empty());
    }
    let player = game.world().find_by_name("Player").unwrap();
    let at = game.world().transform(player).unwrap().translation;
    // It stands on the ground, inside of the walls.
    assert!(
        at.y.abs() < 1.5 && at.x.abs() < 6.0 && at.z.abs() < 6.0,
        "{at:?}"
    );
}

#[test]
fn the_command_line_says_what_is_wrong() {
    let folder = Folder::new("wrong");
    let wrong = folder.0.join("wrong.luau");
    std::fs::write(
        &wrong,
        "print('before')\nlocal nothing = nil\nreturn nothing.x\n",
    )
    .unwrap();
    let wrong = wrong.to_str().unwrap();
    let main = "levels/main.bslevel";
    let before = std::fs::read(folder.file(main)).unwrap();
    for (arguments, why) in [
        (&["--script", wrong, main][..], "3"),
        (&["--script", "tools/none.luau", main], "tools/none.luau"),
        (&["--script", "tools/camp.luau"], "usage"),
        (&["--agent"], "usage"),
        (&["--agent", "levels/none.txt"], "none.txt"),
    ] {
        let done = forge(&folder, arguments);
        let said = String::from_utf8_lossy(&done.stderr);
        assert!(!done.status.success(), "{arguments:?}");
        assert!(said.contains(why), "{arguments:?}: {said}");
    }
    assert_eq!(std::fs::read(folder.file(main)).unwrap(), before);
}

#[test]
fn an_agent_talks_to_the_program_through_its_input_and_output() {
    let folder = Folder::new("pipe");
    let mut forge = Command::new(env!("CARGO_BIN_EXE_forge-studio"));
    forge.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
    forge.arg("--agent").arg(folder.game());
    let pipes = forge.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut forge = pipes.spawn().unwrap();
    let asked = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"run","arguments":{"command":"object.list"}}}
"#;
    forge
        .stdin
        .take()
        .unwrap()
        .write_all(asked.as_bytes())
        .unwrap();
    let done = forge.wait_with_output().unwrap();
    assert!(done.status.success());
    let answers = String::from_utf8(done.stdout).unwrap();
    let answers: Vec<JsonValue> = answers.lines().map(json).collect();
    assert_eq!(answers.len(), 2);
    let listed = line(&answers[1]);
    assert!(
        listed.contains("Player") && listed.contains("\"isError\":false"),
        "{listed}"
    );
}
