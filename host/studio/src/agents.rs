//! The commands of the level editor for agents, over the Model Context Protocol.
//!
//! An agent starts `forge-studio --agent LEVEL` and talks to it through standard input and output.
//! No port is opened. Every command stays in the project folder and is one step to undo, and only
//! `level.save` writes the level.

use agent_api::JsonValue;
use agent_api::mcp::json_obj;
use agent_api::mcp_server::{Part, ToolInfo, Tools};
use game_editor::commands::{Desk, in_project};
use level_screen::LevelScreen;
use reflect::command::{Command, CommandDesc, Effect, Loose, Refusal};

use crate::headless::Headless;

/// Sides of a picture if nobody says how large it should be.
const SIZE: [u32; 2] = [1024, 640];
const SMALLEST: f64 = 64.0;
const LARGEST: f64 = 2048.0;

pub struct Agent {
    pub level: Headless,
    /// It may look at the level, and not change it.
    looks_only: bool,
}

fn text(words: &str) -> JsonValue {
    JsonValue::String(words.to_owned())
}

/// The schema of a value.
fn is(kind: &str, about: &str) -> JsonValue {
    json_obj(vec![("type", text(kind)), ("description", text(about))])
}

fn list(kind: &str, about: &str) -> JsonValue {
    let items = json_obj(vec![("type", text(kind))]);
    json_obj(vec![
        ("type", text("array")),
        ("items", items),
        ("description", text(about)),
    ])
}

fn inputs(fields: Vec<(&str, JsonValue)>, needed: &[&str]) -> JsonValue {
    let needed = needed.iter().map(|name| text(name)).collect();
    json_obj(vec![
        ("type", text("object")),
        ("properties", json_obj(fields)),
        ("required", JsonValue::Array(needed)),
        ("additionalProperties", JsonValue::Bool(false)),
    ])
}

fn shown(refusal: &Refusal) -> String {
    format!("{}: {refusal}", refusal.kind())
}

impl Agent {
    pub fn new(level: Headless, looks_only: bool) -> Self {
        Self { level, looks_only }
    }

    /// What an agent can call.
    fn commands(&self) -> impl Iterator<Item = &'static CommandDesc> {
        let looks_only = self.looks_only;
        let all = LevelScreen::table().iter().map(Command::desc);
        all.filter(move |desc| match desc.effect {
            Effect::Asks => false,
            Effect::Looks | Effect::Shows => true,
            Effect::Changes | Effect::Files => !looks_only,
        })
    }

    fn describe(&self, given: &Loose) -> Result<Vec<Part>, String> {
        let all: Vec<&CommandDesc> = self.commands().collect();
        if let Some(names) = given.get("names") {
            let names = names.list().ok_or("`names` should be a list")?;
            let mut chosen = Vec::new();
            for name in names.iter().filter_map(Loose::text) {
                let own = LevelScreen::table().get(name).map_err(|e| shown(&e))?;
                let own = all.iter().find(|desc| desc.name == own.desc().name);
                chosen.push(*own.ok_or_else(|| format!("`{name}` cannot be used from here"))?);
            }
            return Ok(vec![Part::Text(game_script::command_definitions(&chosen))]);
        }
        let find = given.get("find").and_then(Loose::text).unwrap_or_default();
        let words: Vec<String> = find.split_whitespace().map(str::to_lowercase).collect();
        let mut lines = String::new();
        for desc in all {
            let line = format!("{} – {}\n", desc.full_name(), desc.help);
            let small = line.to_lowercase();
            if words.iter().all(|word| small.contains(word)) {
                lines += &line;
            }
        }
        if lines.is_empty() {
            return Err(format!("no command has to do with `{find}`"));
        }
        Ok(vec![Part::Text(lines)])
    }

    fn command(&mut self, name: &str, given: &Loose) -> Result<Vec<Part>, String> {
        let desc = LevelScreen::table().get(name).map_err(|e| shown(&e))?;
        if !self.commands().any(|known| known.name == desc.desc().name) {
            return Err(format!("not_now: `{name}` cannot be used from here"));
        }
        let answer = self.level.run(name, given).map_err(|e| shown(&e))?;
        Ok(vec![Part::Text(answer.to_json())])
    }

    fn look(&mut self, given: &Loose) -> Result<Vec<Part>, String> {
        let side = |name: &str, usual: u32| match given.get(name).map(|side| (side, side.number()))
        {
            None => Ok(usual),
            Some((_, Some(side))) if (SMALLEST..=LARGEST).contains(&side) => Ok(side as u32),
            Some((side, _)) => Err(format!(
                "inputs: `{name}` is {side}, but goes from {SMALLEST} to {LARGEST}"
            )),
        };
        let size = [side("width", SIZE[0])?, side("height", SIZE[1])?];
        let place = ["at", "from", "fov"].into_iter().filter_map(|name| {
            let value = given.get(name)?.clone();
            Some((name.to_owned(), value))
        });
        let place: std::collections::BTreeMap<_, _> = place.collect();
        if !place.is_empty() {
            let place = Loose::Map(place);
            self.level.run("view.look", &place).map_err(|e| shown(&e))?;
        } else if given.get("whole") == Some(&Loose::Bool(true)) {
            let place = |at: [f64; 3]| Loose::List(at.map(Loose::Number).to_vec());
            let above = Loose::from([("from", place([4.0, 8.0, 9.0])), ("at", place([0.0; 3]))]);
            self.level.run("view.look", &above).map_err(|e| shown(&e))?;
            // Without anything chosen it is all of it.
            let chosen = self.level.screen.session().editor.selection().clone();
            self.level.screen.session_mut().editor.select([]);
            let shown_all = self.level.run("view.frame", &Loose::None);
            self.level.screen.session_mut().editor.select(chosen);
            shown_all.map_err(|e| shown(&e))?;
        }
        let (image, problem) = self.level.picture(size)?;
        let png = image.encode_png().map_err(|e| e.to_string())?;
        let mut parts = vec![Part::Png(png)];
        parts.extend(problem.map(Part::Text));
        Ok(parts)
    }
}

/// What `play` takes. `docs/WORLD.md` has all of it.
const DOING: &str = "One instruction on a line, in steps of 1/60 s. `wait 60`; `until 600 CHECK` \
    waits for a check, `expect CHECK` ends the game if it is not true; `hold w`, `let go w`, `tap \
    space`, `tap mouse:left`, `look 40 -5` for the mouse, `aim Guard 1.5` turns the camera to an \
    object; `go Player 3 -4 by camera` walks to x and z; `press \"Start\"` clicks on that part of a \
    menu; `picture name.png` shows what the player sees, at most 12 times, and after a jump in time \
    `picture name.png after 240` plays so many steps first with each of them drawn, or light of \
    before is still there; `size 1280 720`; `show \
    Player` prints where it is and its properties. A CHECK is `won`, `lost`, `there NAME`, `gone \
    NAME`, `reads \"words\"`, `open MENU`, `closed MENU`, `heard SOUND` or `NAME property > 3`, and \
    several with `or` between them. Names with spaces are in quotes. A script that goes wrong ends \
    the game.";

/// The folder of instructions for games.
const REHEARSALS: &str = "rehearsals/";

impl Agent {
    fn play(&mut self, given: &Loose) -> Result<Vec<Part>, String> {
        let doing = given.get("doing").and_then(Loose::text);
        let doing = doing.ok_or("inputs: `doing` is missing")?;
        let keep = given.get("keep").and_then(Loose::text);
        let file = match keep {
            Some(path) if path.starts_with(REHEARSALS) && path.ends_with(".txt") => {
                Some((path, in_project(self.level.screen.session(), path)?))
            }
            Some(path) => {
                return Err(format!(
                    "inputs: `{path}` should be a .txt file in the folder {REHEARSALS}"
                ));
            }
            None => None,
        };
        let (done, watched) = self.level.rehearse(doing);
        let mut said = watched.lines.join("\n");
        if !said.is_empty() {
            said.push('\n');
        }
        said += &match &done {
            Ok(done) => done.to_string(),
            Err(why) => format!("It ended early: {why}"),
        };
        if let (Ok(_), Some((path, file))) = (&done, file) {
            let folder = file.parent().unwrap_or(&file);
            std::fs::create_dir_all(folder).map_err(|e| format!("{path}: {e}"))?;
            let text = format!("{}\n", doing.trim_end());
            studio_ui::document::write(&file, text)?;
            said += &format!("\nThe instructions are in `{path}` now.");
        }
        let mut parts = vec![Part::Text(said)];
        for (name, png) in watched.pictures {
            parts.extend([Part::Text(name), Part::Png(png)]);
        }
        Ok(parts)
    }
}

impl Tools for Agent {
    fn name(&self) -> &'static str {
        "forge-studio"
    }

    fn version(&self) -> &'static str {
        env!("CARGO_PKG_VERSION")
    }

    fn instructions(&self) -> String {
        let place = self.level.screen.session().path().file_name();
        let level = place.unwrap_or_default().to_string_lossy();
        format!(
            "The level `{level}` is open in the level editor of Forge. All that people can do there \
             is a command, such as `object.create`: `commands` lists them and says what they take. \
             `run` runs one. `script` runs Luau that calls many, as `object.create({{ … }})`; it is \
             the best way to make a lot. `look` shows the level. Lengths are in metres, y is up, \
             turns are in degrees, files are paths in the project. Each `run` and `script` is one \
             step for `level.undo`, and nothing has changed if it fails. The level is written to \
             its file by `level.save` only."
        )
    }

    fn list(&self) -> Vec<ToolInfo> {
        let picture = || is("boolean", "Show the level afterwards.");
        let mut all = vec![ToolInfo {
            name: "commands",
            description:
                "Lists the commands with a line about each. With `names`, everything about \
                          those: inputs, ranges, usual values and answers, as Luau types."
                    .to_owned(),
            input: inputs(
                vec![
                    ("find", is("string", "Only commands with these words.")),
                    ("names", list("string", "Such as `object.create`.")),
                ],
                &[],
            ),
            looks_only: true,
        }];
        all.push(ToolInfo {
            name: "run",
            description: "Runs one command and gives its answer as JSON.".to_owned(),
            input: inputs(
                vec![
                    (
                        "command",
                        is(
                            "string",
                            "Its name, such as `object.create`, or with a version as in \
                             `object.create@1`.",
                        ),
                    ),
                    ("inputs", is("object", "What it takes.")),
                    ("picture", picture()),
                ],
                &["command"],
            ),
            looks_only: self.looks_only,
        });
        if !self.looks_only {
            all.push(ToolInfo {
                name: "script",
                description: "Runs a Luau script that calls the commands, such as \
                              `local id = object.create({ name = \"Lamp\", light = true }).id`. All \
                              of it is one step to undo, or nothing if it ends with an error. \
                              Answers with what it printed and returned."
                    .to_owned(),
                input: inputs(
                    vec![
                        ("text", is("string", "The script.")),
                        (
                            "path",
                            is("string", "Instead, one in the folder `tools` of the project."),
                        ),
                        ("arguments", list("string", "What it finds in `arguments`.")),
                        ("seed", is("integer", "Where its random numbers begin.")),
                        ("picture", picture()),
                    ],
                    &[],
                ),
                looks_only: false,
            });
        }
        let place = |about| list("number", about);
        all.push(ToolInfo {
            name: "look",
            description: "Shows the level as a picture. The camera stays where it was put last."
                .to_owned(),
            input: inputs(
                vec![
                    ("from", place("Where the camera stands: x, y and z.")),
                    ("at", place("What it looks at: x, y and z.")),
                    (
                        "fov",
                        is(
                            "number",
                            "How many degrees it sees from top to bottom, such as 20 for something \
                             far away.",
                        ),
                    ),
                    (
                        "whole",
                        is("boolean", "Instead, all of the level from above."),
                    ),
                    ("width", is("integer", "In pixels, usually 1024.")),
                    ("height", is("integer", "In pixels, usually 640.")),
                ],
                &[],
            ),
            looks_only: true,
        });
        let mut fields = vec![("doing", is("string", DOING))];
        if !self.looks_only {
            let about = "Keeps the instructions in this file of the project if all went as they \
                         say, such as `rehearsals/win.txt`. `broadsword-game --rehearse` plays them \
                         again.";
            fields.push(("keep", is("string", about)));
        }
        all.push(ToolInfo {
            name: "play",
            description: "Plays the level as somebody at the keyboard would, by instructions, as \
                          fast as it goes. Answers with what scripts printed, how it went, and the \
                          pictures that the instructions take."
                .to_owned(),
            input: inputs(fields, &["doing"]),
            looks_only: true,
        });
        all
    }

    fn call(&mut self, name: &str, given: &JsonValue) -> Result<Vec<Part>, String> {
        let Loose::Map(mut given) = Loose::from_json(given) else {
            return Err("inputs: they should be a table with names".to_owned());
        };
        let known = self.list().into_iter().find(|tool| tool.name == name);
        let fields = known.as_ref().and_then(|tool| tool.input.get("properties"));
        let fields = fields.and_then(JsonValue::as_object);
        let unknown = given
            .keys()
            .find(|name| !fields.is_some_and(|fields| fields.contains_key(*name)));
        if let Some(unknown) = unknown {
            return Err(format!("inputs: `{name}` does not take `{unknown}`"));
        }
        let picture = given.remove("picture") == Some(Loose::Bool(true));
        let mut parts = match name {
            "commands" => self.describe(&Loose::Map(given))?,
            "run" => {
                let command = given.get("command").and_then(Loose::text);
                let command = command.ok_or("inputs: `command` is missing")?.to_owned();
                let inputs = given.remove("inputs").unwrap_or_default();
                self.command(&command, &inputs)?
            }
            "script" => self.command("script.run", &Loose::Map(given))?,
            "look" => self.look(&Loose::Map(given))?,
            "play" => self.play(&Loose::Map(given))?,
            _ => return Err(format!("there is no tool `{name}`")),
        };
        if picture {
            match self.look(&Loose::None) {
                Ok(view) => parts.extend(view),
                // What the command did is done.
                Err(problem) => parts.push(Part::Text(format!("There is no picture: {problem}"))),
            }
        }
        Ok(parts)
    }
}
