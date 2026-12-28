//! Scripts that call all of the commands: tools that somebody writes for their own project.

use std::collections::BTreeMap;

use game_script::{ScriptLimits, TOOL_FOLDER, Tool, ToolHost, is_tool, run_tool};
use reflect::command::{Command, CommandDesc, Commands, Effect, Loose};
use reflect::reflect;

use super::{Desk, Step, call, command, in_project};
use crate::session::Session;

/// What a script without a file is called in errors.
const UNNAMED: &str = "tools/script.luau";
/// A larger file is no script that somebody wrote.
const MOST_BYTES: u64 = 1 << 20;
/// Printed lines that are kept.
const MOST_LINES: usize = 1_000;
/// Lines before a mistake that are shown with it.
const LAST_LINES: usize = 10;

reflect! {
    #[reflect(version = 1)]
    pub struct Run {
        #[reflect(help = "A script in the folder `tools` of the project.")]
        path: Option<String>,
        #[reflect(help = "What the script says, instead of a file.")]
        text: Option<String>,
        #[reflect(default = Vec::<String>::new(), help = "What the script finds in `arguments`.")]
        arguments: Vec<String>,
        #[reflect(default = 0, help = "Where its random numbers begin. The same seed gives the \
                                       same numbers.")]
        seed: u64
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Ran {
        #[reflect(help = "Its lines, up to the first thousand.")]
        printed: Vec<String>,
        #[reflect(help = "What it returned, as JSON.")]
        returned: Option<String>
    }
}

/// Everything that a script can call: all commands but those that ask somebody at the screen.
fn for_scripts<D>(all: &Commands<D>) -> impl Iterator<Item = &CommandDesc> {
    all.iter()
        .map(Command::desc)
        .filter(|desc| desc.effect != Effect::Asks && desc.name != "script.run")
}

/// What the checker has to know about the commands of `all`.
pub fn definitions<D>(all: &Commands<D>) -> String {
    let all: Vec<&CommandDesc> = for_scripts(all).collect();
    game_script::tool_definitions(&all)
}

struct Host<'a, D> {
    desk: &'a mut D,
    printed: Vec<String>,
}

impl<D: Desk> ToolHost for Host<'_, D> {
    fn call(&mut self, name: &str, inputs: &Loose) -> Result<Loose, String> {
        let all = D::table();
        let command = all.get(name).map_err(|e| e.to_string())?;
        if command.desc().effect == Effect::Asks {
            return Err(format!(
                "`{name}` asks somebody at the screen, so a script cannot use it"
            ));
        }
        call(all, self.desk, name, inputs, Step::default()).map_err(|e| e.to_string())
    }

    fn print(&mut self, line: &str) {
        if self.printed.len() < MOST_LINES {
            self.printed.push(line.to_owned());
        }
    }
}

/// The text of a script: that of an open editor, or else that of the file.
fn text_of<D: Desk>(desk: &D, path: &str) -> Result<String, String> {
    if let Some(text) = desk.text(path) {
        return Ok(text);
    }
    let file = in_project(desk.session(), path)?;
    let bytes = std::fs::metadata(&file)
        .map_err(|e| format!("`{path}` cannot be read: {e}"))?
        .len();
    if bytes > MOST_BYTES {
        return Err(format!("`{path}` is too large for a script"));
    }
    std::fs::read_to_string(&file).map_err(|e| format!("`{path}` cannot be read: {e}"))
}

/// Forgets on every way out that a script runs.
struct Running<'a, D: Desk> {
    desk: &'a mut D,
    patient: bool,
}

impl<D: Desk> Drop for Running<'_, D> {
    fn drop(&mut self) {
        let session = self.desk.session_mut();
        session.scripting = false;
        session.set_patient(self.patient);
    }
}

fn run<D: Desk>(desk: &mut D, what: Run) -> Result<Ran, String> {
    if desk.session().scripting {
        return Err("a script cannot start another one, but it can `require` it".to_owned());
    }
    let (path, text) = match (what.path, what.text) {
        (Some(path), None) if is_tool(&path) => {
            let text = text_of(desk, &path)?;
            (path, text)
        }
        (Some(path), None) => {
            return Err(format!("`{path}` is not in the folder `{TOOL_FOLDER}`"));
        }
        (None, Some(text)) => (UNNAMED.to_owned(), text),
        _ => return Err("a script has either a `path` or a `text`".to_owned()),
    };
    let mut sources = BTreeMap::from([(path.clone(), text)]);
    let mut open = vec![path.clone()];
    while let Some(from) = open.pop() {
        for module in game_script::requires(&from, &sources[&from]) {
            // One that is not there is an error when the script asks for it.
            if !sources.contains_key(&module)
                && let Ok(text) = text_of(desk, &module)
            {
                sources.insert(module.clone(), text);
                open.push(module);
            }
        }
    }
    let tool = Tool {
        path: &path,
        sources: &sources,
        arguments: &what.arguments,
        seed: what.seed,
        limits: ScriptLimits::default(),
    };
    let session = desk.session_mut();
    let patient = session.patient;
    // A script goes on with what a command made, so that has to be there.
    session.set_patient(true);
    session.scripting = true;
    let running = Running { desk, patient };
    let mut host = Host {
        desk: &mut *running.desk,
        printed: Vec::new(),
    };
    let commands: Vec<&CommandDesc> = for_scripts(D::table()).collect();
    let done = run_tool(tool, &commands, &mut host);
    let printed = host.printed;
    drop(running);
    match done {
        Ok(returned) => {
            let returned = (returned != Loose::None).then(|| returned.to_json());
            Ok(Ran { printed, returned })
        }
        Err(fault) => {
            let mut why = fault.to_string();
            let last = printed.len().saturating_sub(LAST_LINES);
            for (i, line) in printed[last..].iter().enumerate() {
                why += if i == 0 { "\nBefore that it said:" } else { "" };
                why += &format!("\n    {line}");
            }
            Err(why)
        }
    }
}

impl Session {
    /// The scripts of the project that use the commands, by their paths.
    pub fn tools(&self) -> Vec<String> {
        let mut found = Vec::new();
        let mut folders = vec![TOOL_FOLDER.trim_end_matches('/').to_owned()];
        while let Some(folder) = folders.pop() {
            let entries = std::fs::read_dir(self.root().join(&folder));
            for entry in entries.into_iter().flatten().flatten() {
                let (Ok(kind), Some(name)) =
                    (entry.file_type(), entry.file_name().into_string().ok())
                else {
                    continue;
                };
                let path = format!("{folder}/{name}");
                if kind.is_dir() {
                    folders.push(path);
                } else if name.ends_with(".luau") {
                    found.push(path);
                }
            }
        }
        found.sort();
        found
    }
}

pub(super) fn add<D: Desk + 'static>(all: &mut Commands<D>) {
    let help = "Runs a script that uses the commands. All that it does is one step to undo, and if \
                it ends with an error, nothing has changed. It has the limits of the scripts of a \
                game.";
    all.add(command(
        ("script.run", "Run Script", help),
        Effect::Changes,
        run,
    ));
}
