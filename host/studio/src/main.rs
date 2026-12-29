//! ```text
//! forge-studio [level or project folder]
//! forge-studio --script [--apart] [--from FOLDER]… [--to FOLDER] SCRIPT LEVEL [words for the script…]
//! forge-studio --agent [--look-only] [--apart] [--from FOLDER]… [--to FOLDER] LEVEL
//! ```
//!
//! The last two open no window. The first of them runs a script that works on the level with the
//! commands of the editor; it has to save the level itself, with `level.save()`. The second offers
//! the commands to an agent over the Model Context Protocol, on standard input and output. For both
//! a level that is not there yet is a new one. If a window of this user has the level open, they
//! work on it there, unless `--apart` is given.

// A program with a window has no console on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use agent_api::mcp_server::Server;
use level_screen::Outside;
use reflect::command::Loose;
use studio::agents::Agent;
use studio::files::system_dialogs;
use studio::headless::Headless;
use studio::settings::Store;
use studio::{Output, Studio};
use studio_ui::Ui;
use studio_ui::app::{Options, Runner, Screens};
use studio_ui::egui::ViewportId;
use studio_ui::gpu_screens::GpuScreens;
use studio_ui::software_screens::SoftwareScreens;

profiler::follow_memory!();

fn main() -> ExitCode {
    // Levels are edited and played in here.
    threads::for_frames();
    game_runtime::world::keep_pipelines("studio");
    let mut arguments = std::env::args_os().skip(1).peekable();
    match arguments.peek().and_then(|first| first.to_str()) {
        Some("--script") => return without_window(script(arguments.skip(1).collect())),
        Some("--agent") => return without_window(agent(arguments.skip(1).collect())),
        _ => {}
    }
    let level = arguments.next().map(PathBuf::from);
    let unknown = level
        .as_ref()
        .is_some_and(|path| path.to_string_lossy().starts_with('-'));
    if unknown || arguments.next().is_some() {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    match start(level) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("forge-studio: {error}");
            ExitCode::FAILURE
        }
    }
}

const USAGE: &str = "usage: forge-studio [level or project folder]
       forge-studio --script [options] SCRIPT LEVEL [words for the script…]
       forge-studio --agent [--look-only] [options] LEVEL

options for both:
  --apart        works on a copy, even if a window has the level open
  --from FOLDER  files can be brought into the project from there; can be there more than once
  --to FOLDER    exported games are written there";

fn without_window(done: Result<(), String>) -> ExitCode {
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            eprintln!("{problem}");
            ExitCode::FAILURE
        }
    }
}

/// Takes an option away from the front, if it is there.
fn option(arguments: &mut Vec<OsString>, name: &str) -> bool {
    let there = arguments.first().is_some_and(|first| first == name);
    if there {
        arguments.remove(0);
    }
    there
}

/// What can stand before the level, in any order.
#[derive(Default)]
struct Given {
    looks_only: bool,
    apart: bool,
    outside: Outside,
}

impl Given {
    /// Takes the options away from the front.
    fn take(arguments: &mut Vec<OsString>) -> Result<Self, String> {
        let mut given = Self::default();
        loop {
            if option(arguments, "--look-only") {
                given.looks_only = true;
            } else if option(arguments, "--apart") {
                given.apart = true;
            } else if option(arguments, "--from") {
                given.outside.from.push(folder(arguments, "--from")?);
            } else if option(arguments, "--to") {
                given.outside.to = Some(folder(arguments, "--to")?);
            } else {
                return Ok(given);
            }
        }
    }

    fn open(self, level: &OsString, who: &'static str) -> Result<Headless, String> {
        let mut level = Headless::open(Path::new(level))?;
        level.screen.outside = self.outside;
        if let Some(folder) = studio::door::folder().filter(|_| !self.apart) {
            level.share(folder, who);
        }
        Ok(level)
    }
}

/// The folder after an option.
fn folder(arguments: &mut Vec<OsString>, option: &str) -> Result<PathBuf, String> {
    if arguments.is_empty() {
        return Err(USAGE.to_owned());
    }
    let folder = PathBuf::from(arguments.remove(0));
    let shown = |why: std::io::Error| format!("{option} {}: {why}", folder.display());
    // Whatever becomes of the folder that the program was started in, this one stays.
    let whole = folder.canonicalize().map_err(shown)?;
    match whole.is_dir() {
        true => Ok(whole),
        false => Err(format!("{option} {} is no folder", folder.display())),
    }
}

/// Runs a script on a level. What it prints goes to standard output, and what it returns after
/// that, as one line of JSON.
fn script(mut arguments: Vec<OsString>) -> Result<(), String> {
    let given = Given::take(&mut arguments)?;
    let [script, level, words @ ..] = &arguments[..] else {
        return Err(USAGE.to_owned());
    };
    let mut level = given.open(level, "script")?;
    let root = level.screen.session().root().to_owned();
    let file = Path::new(script);
    // One of the project has its own folder, from where it finds others.
    let whole = file.canonicalize();
    let whole = whole.map_err(|e| format!("{}: {e}", file.display()))?;
    let inside = whole.strip_prefix(&root).ok().and_then(Path::to_str);
    let inside = inside.map(|path| path.replace(std::path::MAIN_SEPARATOR, "/"));
    let source = match inside.filter(|path| game_script::is_tool(path)) {
        Some(path) => ("path", path.as_str().into()),
        None => {
            let text = std::fs::read_to_string(&whole);
            let text = text.map_err(|e| format!("{}: {e}", file.display()))?;
            ("text", text.as_str().into())
        }
    };
    let words = words
        .iter()
        .map(|word| Loose::from(&*word.to_string_lossy()));
    let inputs = Loose::from([source, ("arguments", Loose::List(words.collect()))]);
    let answer = level
        .run("script.run", &inputs)
        .map_err(|e| e.to_string())?;
    let printed = answer.get("printed").and_then(Loose::list);
    for line in printed
        .unwrap_or_default()
        .iter()
        .chain(answer.get("returned"))
    {
        println!("{}", line.text().unwrap_or_default());
    }
    if level.in_window() {
        eprintln!("The level is open in a window, and this was done there.");
        return Ok(());
    }
    if level.unsaved() {
        eprintln!("The level was changed and not saved. A script saves it with level.save().");
    }
    let files = level.unsaved_files();
    if !files.is_empty() {
        let files = files.join(", ");
        eprintln!("Changed and not saved: {files}. A script saves files with file.save().");
    }
    Ok(())
}

fn agent(mut arguments: Vec<OsString>) -> Result<(), String> {
    let given = Given::take(&mut arguments)?;
    let [level] = &arguments[..] else {
        return Err(USAGE.to_owned());
    };
    let looks_only = given.looks_only;
    let agent = Agent::new(given.open(level, "agent")?, looks_only);
    let (input, output) = (std::io::stdin().lock(), std::io::stdout().lock());
    Server::new(agent)
        .serve(input, output)
        .map_err(|e| e.to_string())
}

fn start(level: Option<PathBuf>) -> Result<(), String> {
    let store = Store::of_user(|name| std::env::var_os(name));
    let mut studio = Studio::new(store, system_dialogs());
    let mut options = Options::default();
    options.window.size = studio.settings().window.map_or((1440, 900), Into::into);
    options.window.min_size = (640, 400);
    if let Some(level) = level {
        studio.open(&level);
    }
    match Runner::new("Studio", options, GpuScreens::default()) {
        Ok(mut runner) => {
            let output = runner.with_screens(|screens| screens.output());
            run(&mut runner, studio, output)
        }
        Err(error) => {
            studio.warn(format!(
                "There is no usable graphics card, so levels show as lines: {error}"
            ));
            let screens = SoftwareScreens::default();
            run(&mut Runner::new("Studio", options, screens)?, studio, None)
        }
    }
}

fn run<S: Screens + 'static>(
    runner: &mut Runner<S>,
    mut studio: Studio,
    output: Option<Output>,
) -> Result<(), String> {
    let waker = runner.with_window(ViewportId::ROOT, |window| window.waker());
    if let (Some(waker), Some(folder)) = (waker, studio::door::folder()) {
        studio.share(folder, move || waker.wake());
    }
    while runner.step(&mut |ui: &mut Ui| studio.show(ui, output.as_ref()))? {
        profiler::frame();
        studio.serve();
        for problem in runner.take_problems() {
            studio.warn(problem);
        }
        let size = runner.with_window(ViewportId::ROOT, |window| {
            let scale = window.scale();
            let (width, height) = window.size();
            [width, height].map(|side| (side as f32 / scale).round() as u32)
        });
        if let Some(size) = size.filter(|size| !size.contains(&0)) {
            studio.resized(size);
        }
        runner.sleep();
    }
    studio.finish()
}
