//! All scripts of a project, checked beside the interface.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use script_check::{Ask, Asked, Place, Problem, Service, Severity};
use studio_ui::Context;

use crate::stops::{Standing, Stops};

/// Seconds between looks at whether another program changed a script.
const LOOK: f64 = 1.0;
/// What Luau calls its settings for a folder.
const SETTINGS: &str = ".luaurc";
/// A larger file is no script that somebody wrote. The level refuses it, too.
pub const MOST_BYTES: u64 = 1 << 20;

/// When a file was written and how long it is, or nothing if it is not there.
pub type Stamp = Option<(SystemTime, u64)>;

pub fn stamp(file: &Path) -> Stamp {
    let about = std::fs::metadata(file)
        .ok()
        .filter(|about| about.is_file())?;
    Some((about.modified().ok()?, about.len()))
}

/// What the files say, and what editors that are open say instead.
pub struct Scripts {
    root: PathBuf,
    /// Begins with the first script.
    service: Option<Service>,
    /// Makes what tool scripts can use.
    tools: fn() -> String,
    files: BTreeMap<String, Stamp>,
    settings: BTreeMap<String, Stamp>,
    /// Scripts whose text comes from an editor.
    open: BTreeSet<String>,
    /// Scripts whose file counts again and was not read since.
    closed: BTreeSet<String>,
    /// Files that were written since the last call of [`Self::take_changed`].
    changed: Vec<String>,
    problems: BTreeMap<String, Vec<Problem>>,
    settings_problems: BTreeMap<String, String>,
    answers: Vec<Asked>,
    revision: u64,
    looked: f64,
    /// Why nothing is checked.
    failed: Option<String>,
    /// Where the scripts of a game stop.
    pub stops: Stops,
    /// Where one of them stands still now.
    pub standing: Option<Standing>,
}

impl Scripts {
    /// `tools` makes what the scripts in the folder `tools` can use, as type definitions.
    pub fn new(root: &Path, tools: fn() -> String) -> Self {
        Self {
            root: root.to_owned(),
            service: None,
            tools,
            files: BTreeMap::new(),
            settings: BTreeMap::new(),
            open: BTreeSet::new(),
            closed: BTreeSet::new(),
            changed: Vec::new(),
            problems: BTreeMap::new(),
            settings_problems: BTreeMap::new(),
            answers: Vec::new(),
            revision: 0,
            looked: f64::NEG_INFINITY,
            failed: None,
            stops: Stops::default(),
            standing: None,
        }
    }

    /// Look at the files again in the next frame.
    pub fn look_again(&mut self) {
        self.looked = f64::NEG_INFINITY;
    }

    /// Take over what was found out, and look at the files now and then. `paths` are all scripts of
    /// the project. Call it once per frame.
    pub fn update(&mut self, ctx: &Context, paths: &[String]) {
        let time = ctx.input(|input| input.time);
        // New ones at once, or a change right after that would go unnoticed.
        if time - self.looked > LOOK || paths.len() != self.files.len() {
            self.looked = time;
            self.look(ctx, paths);
        }
        let Some(service) = &mut self.service else {
            return;
        };
        let news = service.news();
        for (path, problems) in news.problems {
            // It may have gone while it was checked.
            if self.files.contains_key(&path) || self.open.contains(&path) {
                self.problems.insert(path, problems);
                self.revision += 1;
            }
        }
        for (folder, problem) in news.settings {
            self.settings_problems.insert(folder, problem);
            self.revision += 1;
        }
        if let Some(failed) = news.failed {
            self.failed = Some(failed);
            self.revision += 1;
        }
        self.answers.extend(news.answers);
    }

    fn look(&mut self, ctx: &Context, paths: &[String]) {
        let gone: Vec<String> = (self.files.keys())
            .filter(|known| !paths.contains(known))
            .cloned()
            .collect();
        for path in gone {
            self.files.remove(&path);
            if !self.open.contains(&path) {
                self.set(ctx, &path, None);
            }
        }
        let mut folders = BTreeSet::new();
        for path in paths {
            let mut folder = path.as_str();
            while let Some((parent, _)) = folder.rsplit_once('/') {
                folder = parent;
                folders.insert(folder.to_owned());
            }
            folders.insert(String::new());
        }
        // The settings first, so that nothing is checked twice.
        for folder in folders {
            let file = self.root.join(&folder).join(SETTINGS);
            let now = stamp(&file);
            if self.settings.get(&folder).copied().flatten() == now {
                continue;
            }
            let text = now.and_then(|_| std::fs::read_to_string(&file).ok());
            self.settings.insert(folder.clone(), now);
            self.settings_problems.remove(&folder);
            self.revision += 1;
            self.service(ctx).set_settings(&folder, text);
        }
        for path in paths {
            let file = self.root.join(path);
            let now = stamp(&file);
            let old = self.files.insert(path.clone(), now);
            let same = old == Some(now);
            if !same && old.is_some() {
                self.changed.push(path.clone());
            }
            let closed = self.closed.remove(path);
            if (closed || !same) && !self.open.contains(path) {
                self.read(ctx, path);
            }
        }
    }

    fn read(&mut self, ctx: &Context, path: &str) {
        let known = self.files.get(path).copied().flatten();
        let fits = known.is_some_and(|(_, bytes)| bytes <= MOST_BYTES);
        let text = fits
            .then(|| std::fs::read(self.root.join(path)).ok())
            .flatten();
        // Luau reads bytes, and says itself what is wrong with them.
        let text = text.map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        self.set(ctx, path, text);
    }

    fn set(&mut self, ctx: &Context, path: &str, text: Option<String>) {
        if text.is_none() && self.problems.remove(path).is_some() {
            self.revision += 1;
        }
        self.service(ctx).set(path, text);
    }

    fn service(&mut self, ctx: &Context) -> &mut Service {
        self.service.get_or_insert_with(|| {
            let ctx = ctx.clone();
            Service::new(move || ctx.request_repaint(), self.tools)
        })
    }

    /// An editor has this text now. It counts instead of the file until [`Self::close`].
    pub fn write(&mut self, ctx: &Context, path: &str, text: &str) {
        if self.open.insert(path.to_owned()) {
            self.service(ctx).look_at(path);
        }
        self.set(ctx, path, Some(text.to_owned()));
    }

    /// Check this one before the others.
    pub fn look_at(&mut self, ctx: &Context, path: &str) {
        self.service(ctx).look_at(path);
    }

    /// The file counts again.
    pub fn close(&mut self, path: &str) {
        if self.open.remove(path) {
            // Reading it needs a context, and the next look has one.
            self.closed.insert(path.to_owned());
            if let Some(service) = &mut self.service
                && stamp(&self.root.join(path)).is_none()
            {
                service.set(path, None);
                self.problems.remove(path);
                self.revision += 1;
            }
            self.look_again();
        }
    }

    /// Closes all scripts whose editors are gone.
    pub fn close_others(&mut self, open: impl Fn(&str) -> bool) {
        let gone: Vec<String> = (self.open.iter())
            .filter(|path| !open(path))
            .cloned()
            .collect();
        for path in gone {
            self.close(&path);
        }
    }

    /// Scripts whose files were written, here or by another program, since the last call.
    pub fn take_changed(&mut self) -> Vec<String> {
        std::mem::take(&mut self.changed)
    }

    /// A line of a script, as it is in its file.
    pub fn line(&self, path: &str, line: usize) -> String {
        let text = std::fs::read_to_string(self.root.join(path)).unwrap_or_default();
        text.lines().nth(line).unwrap_or_default().to_owned()
    }

    /// Asks about a place in a script. The number is that of the answer.
    pub fn ask(&mut self, ctx: &Context, path: &str, at: Place, ask: Ask) -> u64 {
        self.service(ctx).ask(path, at, ask)
    }

    /// The answers for a script that came since the last call.
    pub fn answers(&mut self, path: &str) -> Vec<Asked> {
        let (mine, others) = (self.answers.drain(..)).partition(|asked| asked.script == path);
        self.answers = others;
        mine
    }

    /// Changes whenever [`Self::problems`] does.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// What is wrong, by the path of the script. A script that was not checked yet is not there.
    pub fn problems(&self) -> &BTreeMap<String, Vec<Problem>> {
        &self.problems
    }

    /// Folders with settings that cannot be read, and why.
    pub fn settings_problems(&self) -> impl Iterator<Item = (String, &str)> {
        self.settings_problems.iter().map(|(folder, problem)| {
            let path = match folder.as_str() {
                "" => SETTINGS.to_owned(),
                folder => format!("{folder}/{SETTINGS}"),
            };
            (path, problem.as_str())
        })
    }

    /// Why no script is checked, if that is so.
    pub fn failed(&self) -> Option<&str> {
        self.failed.as_deref()
    }

    /// Whether something is still to be checked.
    pub fn is_busy(&self) -> bool {
        self.service.as_ref().is_some_and(Service::is_busy)
    }

    /// The first error in a script in one line, and how many more there are.
    pub fn in_short(&self, path: &str) -> Option<String> {
        let first = self.error_in(path)?;
        let errors = self.problems[path]
            .iter()
            .filter(|one| is_error(one))
            .count();
        let text = first.text.lines().next().unwrap_or_default();
        let mut short = format!("Line {}: {text}", first.range.start.line + 1);
        if errors > 1 {
            short += &format!(" (and {} more)", errors - 1);
        }
        Some(short)
    }

    /// The first error in a script, if it has one.
    pub fn error_in(&self, path: &str) -> Option<&Problem> {
        self.problems
            .get(path)?
            .iter()
            .find(|problem| is_error(problem))
    }
}

/// What is wrong with these scripts of a project, once all of them are checked. `open` are texts that editors
/// have and that are not saved.
pub fn check_all(
    root: &Path,
    paths: &[String],
    open: &BTreeMap<String, String>,
    tools: impl FnOnce() -> String + Send,
) -> Result<BTreeMap<String, Vec<Problem>>, String> {
    let read = |path: &str| {
        let bytes = std::fs::read(root.join(path)).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    };
    let (mut scripts, mut settings) = (BTreeMap::new(), BTreeMap::new());
    for path in paths {
        let text = open.get(path).cloned().or_else(|| read(path));
        scripts.extend(text.map(|text| (path.clone(), text)));
        let ends = path.match_indices('/').map(|(at, _)| &path[..=at]);
        for folder in std::iter::once("").chain(ends) {
            if !settings.contains_key(folder)
                && let Some(text) = read(&format!("{folder}{SETTINGS}"))
            {
                settings.insert(folder.to_owned(), text);
            }
        }
    }
    script_check::check_once(&scripts, &settings, tools)
}

/// Whether a script with this problem does not do what its writer meant.
pub fn is_error(problem: &Problem) -> bool {
    matches!(problem.severity, Severity::Syntax | Severity::Type)
}
