//! Scripts that call all of the commands: tools that somebody writes for their own project.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use corosensei::stack::DefaultStack;
use corosensei::{Coroutine, CoroutineResult, Yielder};
use game_script::{Fault, ScriptLimits, TOOL_FOLDER, Tool, ToolHost, is_tool, run_tool};
use reflect::command::{self, Command, CommandDesc, Commands, Effect, Loose, Refusal};
use reflect::desc::{Kind, Reflect as _};
use reflect::macros::Field as _;
use reflect::reflect;

use super::levels::{Play, Played, Playing};
use super::{Desk, Step, call, in_project};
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

fn call_for_script<D: Desk>(desk: &mut D, name: &str, inputs: &Loose) -> Result<Loose, String> {
    let all = D::table();
    let command = all.get(name).map_err(|e| e.to_string())?;
    if command.desc().effect == Effect::Asks {
        return Err(format!(
            "`{name}` asks somebody at the screen, so a script cannot use it"
        ));
    }
    call(all, desk, name, inputs, Step::default()).map_err(|e| e.to_string())
}

impl<D: Desk> ToolHost for Host<'_, D> {
    fn call(&mut self, name: &str, inputs: Loose) -> Result<Loose, String> {
        call_for_script(self.desk, name, &inputs)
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

/// A script that is ready to run, with the modules that it can `require`.
struct Ready {
    path: String,
    sources: BTreeMap<String, String>,
    arguments: Vec<String>,
    seed: u64,
}

impl Ready {
    fn read<D: Desk>(desk: &D, what: Run) -> Result<Self, String> {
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
        Ok(Self {
            path,
            sources,
            arguments: what.arguments,
            seed: what.seed,
        })
    }

    fn run<D: Desk>(&self, host: &mut dyn ToolHost) -> Result<Loose, Box<Fault>> {
        let tool = Tool {
            path: &self.path,
            sources: &self.sources,
            arguments: &self.arguments,
            seed: self.seed,
            limits: ScriptLimits::tools(),
        };
        let commands: Vec<&CommandDesc> = for_scripts(D::table()).collect();
        run_tool(tool, &commands, host)
    }
}

/// What is said about a script that is over.
fn report(done: Result<Loose, Box<Fault>>, printed: Vec<String>) -> Result<Ran, String> {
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
    let ready = Ready::read(desk, what)?;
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
    let done = ready.run::<D>(&mut host);
    let printed = host.printed;
    drop(running);
    report(done, printed)
}

// --- A little at a time ------------------------------------------------------

/// Room for the interpreter. Only what is used of it takes memory.
const STACK: usize = 8 * 1024 * 1024;
/// How long a script waits for a model. After that the command that needs it says what is wrong.
const WAITS: Duration = Duration::from_secs(30);
const PLAY: &str = "level.play";
const STOPPED: &str = "the script was stopped, so nothing has changed";

/// A command that the script asks for.
struct Asks {
    name: String,
    inputs: Loose,
    /// The models that it names are being read.
    waits: Option<Instant>,
}

/// It waits for the answer to what it asks, or only lets others go first.
type Fiber = Coroutine<Result<Loose, String>, Option<Asks>, Result<Loose, Box<Fault>>>;
type Printed = Rc<RefCell<Vec<String>>>;

/// What the script talks to on its stack. It waits there until somebody has done what it asks.
struct Away<'a> {
    yielder: &'a Yielder<Result<Loose, String>, Option<Asks>>,
    printed: Printed,
}

impl ToolHost for Away<'_> {
    fn call(&mut self, name: &str, inputs: Loose) -> Result<Loose, String> {
        self.yielder.suspend(Some(Asks {
            name: name.to_owned(),
            inputs,
            waits: None,
        }))
    }

    fn rest(&mut self) -> bool {
        self.yielder.suspend(None).is_ok()
    }

    fn print(&mut self, line: &str) {
        let mut printed = self.printed.borrow_mut();
        if printed.len() < MOST_LINES {
            printed.push(line.to_owned());
        }
    }
}

/// A script that runs a little at a time, so that a window can go on meanwhile. As with
/// `script.run`, all that it does is one step to undo, or nothing.
///
/// Between [`Self::start`] and the end nobody else may change the level: see
/// [`crate::level_edit::LevelEditor::grouping`].
pub struct Script {
    fiber: Fiber,
    asks: Option<Asks>,
    printed: Printed,
    /// The name of the step.
    label: String,
    playing: Option<Playing>,
    stopped: bool,
    commands: u64,
}

impl Script {
    /// Begins a script. `inputs` are those of `script.run`, and `label` is the name of the step.
    /// Go on with [`Self::go_on`] until it says how it went.
    pub fn start<D: Desk>(desk: &mut D, inputs: &Loose, label: &str) -> Result<Self, Refusal> {
        let desc = D::table().get("script.run")?.desc();
        desk.may(desc, inputs)?;
        let inputs = command::read(&desc.inputs, inputs).map_err(Refusal::Inputs)?;
        let inputs = Run::from_value(inputs);
        let what = inputs.ok_or_else(|| Refusal::Inputs("the inputs have another shape".into()))?;
        let ready = Ready::read(desk, what).map_err(Refusal::Failed)?;
        let stack = DefaultStack::new(STACK).map_err(|e| Refusal::Failed(e.to_string()))?;
        let printed = Printed::default();
        let lines = printed.clone();
        let body = move |yielder: &Yielder<_, _>, _| {
            let printed = lines;
            ready.run::<D>(&mut Away { yielder, printed })
        };
        desk.session_mut().scripting = true;
        desk.session_mut().editor.begin_group();
        desk.begins();
        Ok(Self {
            fiber: Coroutine::with_stack(stack, body),
            asks: None,
            printed,
            label: label.to_owned(),
            playing: None,
            stopped: false,
            commands: 0,
        })
    }

    /// Lets it end soon, and takes back what it did.
    pub fn stop(&mut self) {
        self.stopped = true;
    }

    /// How many commands it has called.
    pub fn commands(&self) -> u64 {
        self.commands
    }

    /// Goes on until that time, but at least by one command or a little work. Gives what `script.run` gives when it
    /// is over.
    pub fn go_on<D: Desk>(
        &mut self,
        desk: &mut D,
        until: Instant,
    ) -> Option<Result<Loose, Refusal>> {
        let patient = desk.session().patient;
        desk.session_mut().set_patient(true);
        let done = self.slice(desk, until);
        desk.session_mut().set_patient(patient);
        let done = done?;
        let session = desk.session_mut();
        session.scripting = false;
        let done = match self.stopped {
            true => Err(STOPPED.to_owned()),
            false => report(done, self.printed.take()),
        };
        match &done {
            Ok(_) => _ = session.editor.finish_group(&self.label, None),
            Err(_) => session.editor.abort_group(),
        }
        desk.ends(done.is_err());
        let kind = Kind::Struct(Box::new(Ran::desc()));
        let done = done.map(|ran| command::write(&kind, &ran.to_value()));
        Some(done.map_err(Refusal::Failed))
    }

    fn slice<D: Desk>(
        &mut self,
        desk: &mut D,
        until: Instant,
    ) -> Option<Result<Loose, Box<Fault>>> {
        loop {
            let answer = match self.asks.take() {
                // One that goes on in spite of that ends when it rests.
                _ if self.stopped => Err(STOPPED.to_owned()),
                // It begins with its first line, or has rested.
                None => Ok(Loose::None),
                Some(mut asks) => {
                    if !ready(desk.session_mut(), &mut asks, until) {
                        self.asks = Some(asks);
                        return None;
                    }
                    match self.answer(desk, &asks, until) {
                        Some(answer) => answer,
                        None => {
                            self.asks = Some(asks);
                            return None;
                        }
                    }
                }
            };
            match self.fiber.resume(answer) {
                CoroutineResult::Return(done) => return Some(done),
                CoroutineResult::Yield(asks) => {
                    self.commands += u64::from(asks.is_some());
                    self.asks = asks;
                }
            }
            if Instant::now() >= until && !self.stopped {
                return None;
            }
        }
    }

    /// Does what it asks for, or a part of it.
    fn answer<D: Desk>(
        &mut self,
        desk: &mut D,
        asks: &Asks,
        until: Instant,
    ) -> Option<Result<Loose, String>> {
        if asks.name != PLAY {
            return Some(call_for_script(desk, &asks.name, &asks.inputs));
        }
        // The only command that is meant to take long.
        let mut playing = match self.playing.take() {
            Some(playing) => playing,
            None => match begin_to_play(desk, &asks.inputs) {
                Ok(playing) => playing,
                Err(problem) => return Some(Err(problem.to_string())),
            },
        };
        loop {
            match playing.go_on() {
                Err(problem) => return Some(Err(problem)),
                Ok(true) if Instant::now() < until => {}
                Ok(true) => {
                    self.playing = Some(playing);
                    return None;
                }
                Ok(false) => {
                    let kind = Kind::Struct(Box::new(Played::desc()));
                    let played = playing.finish().to_value();
                    return Some(Ok(command::write(&kind, &played)));
                }
            }
        }
    }
}

impl Drop for Script {
    fn drop(&mut self) {
        // Its stack must not be taken away from below the interpreter.
        while self.fiber.started() && !self.fiber.done() {
            drop(self.fiber.resume(Err(STOPPED.to_owned())));
        }
    }
}

fn begin_to_play<D: Desk>(desk: &mut D, inputs: &Loose) -> Result<Playing, Refusal> {
    let desc = D::table().get(PLAY)?.desc();
    desk.may(desc, inputs)?;
    let inputs = command::read(&desc.inputs, inputs).map_err(Refusal::Inputs)?;
    let what = Play::from_value(inputs);
    let what = what.ok_or_else(|| Refusal::Inputs("the inputs have another shape".into()))?;
    Playing::start(desk.session_mut(), &what).map_err(Refusal::Failed)
}

/// Whether the models are there that a command names. They are read on other threads.
fn ready(session: &mut Session, asks: &mut Asks, until: Instant) -> bool {
    fn each_text(value: &Loose, look: &mut dyn FnMut(&str)) {
        match value {
            Loose::Text(text) => look(text),
            Loose::List(items) => items.iter().for_each(|item| each_text(item, look)),
            Loose::Map(map) => map.values().for_each(|item| each_text(item, look)),
            _ => {}
        }
    }
    let since = *asks.waits.get_or_insert_with(|| {
        each_text(&asks.inputs, &mut |text| session.expect(text));
        Instant::now()
    });
    while session.loading() > 0 && since.elapsed() < WAITS {
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
        session.read_on();
    }
    true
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
                it ends with an error, nothing has changed. It can do about a hundred times as much \
                as a script of a game in one step.";
    all.add(super::command(
        ("script.run", "Run Script", help),
        Effect::Changes,
        run,
    ));
}
