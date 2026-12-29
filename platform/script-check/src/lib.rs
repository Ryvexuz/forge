//! Checks game scripts while they are written, with Luau's own type checker.
//!
//! [`Checker`] knows the scripts of a project and the script API of `game-script`. It says what is
//! wrong with them, and what can be typed at a place, what is there and where it comes from.
//! [`Service`] does that on a thread of its own, for editors.

mod docs;
mod once;
mod raw;
mod service;

use std::borrow::Cow;
use std::collections::BTreeMap;

pub use once::check_once;
pub use raw::Token;
use raw::{Question, Raw, Reader};
pub use service::{Answer, Ask, Asked, News, Service};

/// A place in a text: lines and bytes in the line, both from 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Place {
    pub line: u32,
    pub column: u32,
}

impl Place {
    pub const fn new(line: u32, column: u32) -> Self {
        Self { line, column }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Range {
    pub start: Place,
    pub end: Place,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// The script does not run at all.
    Syntax,
    /// It runs, but this is wrong.
    Type,
    /// This looks like a mistake.
    Warning,
    /// Something is never used. An editor shows it paler.
    Unused,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub severity: Severity,
    pub range: Range,
    /// What Luau calls it, such as `LocalUnused`. `--!nolint LocalUnused` turns such a warning off.
    pub code: String,
    pub text: String,
}

/// Where something is made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// The script, or `None` for the script API: a place in [`Checker::api`].
    pub script: Option<String>,
    pub range: Range,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionKind {
    Field,
    Function,
    /// A local or global name.
    Name,
    Keyword,
    /// One of the texts that fit here.
    Text,
    Type,
    /// A module that `require` finds.
    Module,
    /// A function that the game calls, with its whole frame.
    Hook,
    /// A new function that fits here.
    NewFunction,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub label: String,
    pub kind: CompletionKind,
    /// What to write in place of the word at the cursor.
    pub insert: String,
    /// Where the cursor goes, counted from the end of `insert`.
    pub back: usize,
    /// Its type, or the whole head of a function.
    pub detail: String,
    /// What it is good for. Empty if nobody wrote it down.
    pub documentation: String,
    /// It has the type that is wanted here.
    pub fits: bool,
    pub deprecated: bool,
    /// The dot before it has to become a colon.
    pub needs_colon: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completions {
    /// What is replaced: the word at the cursor.
    pub range: Range,
    pub list: Vec<Completion>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hover {
    pub range: Range,
    pub text: String,
    pub documentation: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    pub text: String,
    /// The bytes of `text` with each parameter.
    pub parameters: Vec<(usize, usize)>,
    /// The parameter at the cursor.
    pub active: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignatureHelp {
    /// More than one if the function can be called in several ways.
    pub ways: Vec<Signature>,
    pub documentation: String,
}

/// Longest time for one script. What is not checked by then stays unchecked.
const SECONDS: f64 = 4.0;

/// What Luau has and scripts of Forge do not, apart from [`game_script::REMOVED`].
const NEVER_THERE: &str = "os debug math.randomseed coroutine.finally";

/// The scripts of a project and what is known about them.
pub struct Checker {
    raw: Raw,
    /// What scripts can use, and the functions that the game calls.
    api: Cow<'static, str>,
    hooks: bool,
    /// The scripts as they are now, by their paths in the project.
    texts: BTreeMap<String, String>,
    /// What was found by the way, while a question was answered.
    aside: BTreeMap<String, Vec<Problem>>,
}

impl Checker {
    /// Without scripts yet. Fails only if the script API itself is wrong.
    pub fn new() -> Result<Self, String> {
        Self::with_api(game_script::TYPE_DEFINITIONS.into(), true)
    }

    /// For scripts that use the commands of a program instead of a game. `api` is what
    /// [`game_script::tool_definitions`] says about them.
    pub fn for_tools(api: String) -> Result<Self, String> {
        Self::with_api(api.into(), false)
    }

    fn with_api(api: Cow<'static, str>, hooks: bool) -> Result<Self, String> {
        let removed = format!("{} {NEVER_THERE}", game_script::REMOVED.join(" "));
        Ok(Self {
            raw: Raw::new(
                &api,
                &removed,
                &if hooks {
                    game_script::HOOKS.join(" ")
                } else {
                    String::new()
                },
            )?,
            api,
            hooks,
            texts: BTreeMap::new(),
            aside: BTreeMap::new(),
        })
    }

    /// What scripts can use, as type definitions.
    pub fn api(&self) -> &str {
        &self.api
    }

    /// Stops [`Self::check`] from another thread. Its scripts stay to be checked.
    pub fn token(&self) -> Token {
        self.raw.token()
    }

    /// Adds or changes a script, by its path in the project. `None` once it is gone.
    pub fn set(&mut self, path: &str, text: Option<&str>) {
        // Luau reads bytes, and lines that end with "\r\n" are the same lines.
        if let Err(problem) = self.raw.file(false, path, text) {
            debug_assert!(false, "{problem}");
        }
        self.aside.remove(path);
        match text {
            Some(text) => self.texts.insert(path.to_owned(), text.to_owned()),
            None => self.texts.remove(path),
        };
    }

    /// Sets the `.luaurc` of a folder, which is "" or ends with a slash. Returns what is wrong
    /// with it.
    pub fn set_settings(&mut self, folder: &str, text: Option<&str>) -> Result<(), String> {
        match self.raw.file(true, folder, text)? {
            Some(problem) => Err(problem),
            None => Ok(()),
        }
    }

    pub fn text(&self, path: &str) -> Option<&str> {
        self.texts.get(path).map(String::as_str)
    }

    /// The scripts that changed since they were checked, and those that use them.
    pub fn unchecked(&self) -> Vec<String> {
        self.raw.dirty().unwrap_or_default()
    }

    /// Checks a script and the modules it uses, if they changed. Returns the problems of every
    /// script that was checked. Without any if it was stopped.
    pub fn check(&mut self, path: &str) -> Vec<(String, Vec<Problem>)> {
        self.check_for(path, SECONDS)
    }

    fn check_for(&mut self, path: &str, seconds: f64) -> Vec<(String, Vec<Problem>)> {
        match self.raw.run(path, seconds) {
            Ok(bytes) => Reader::new(&bytes).list(|read| (read.text(), read.list(problem))),
            Err(error) => {
                // The checker gave up on something it was not made for. The script may be right.
                let problem = Problem {
                    severity: Severity::Warning,
                    range: Range::default(),
                    code: "Checker".to_owned(),
                    text: format!("This script could not be checked: {error}"),
                };
                vec![(path.to_owned(), vec![problem])]
            }
        }
    }

    /// Checks everything that is still to be checked.
    pub fn check_all(&mut self) -> BTreeMap<String, Vec<Problem>> {
        let mut all = self.take_checked();
        for path in self.unchecked() {
            if !all.contains_key(&path) || self.is_unchecked(&path) {
                all.extend(self.check(&path));
            }
        }
        all
    }

    /// What questions found out about scripts that were not checked before.
    pub fn take_checked(&mut self) -> BTreeMap<String, Vec<Problem>> {
        std::mem::take(&mut self.aside)
    }

    fn is_unchecked(&self, path: &str) -> bool {
        self.unchecked().iter().any(|unchecked| unchecked == path)
    }

    // The answers below are for the texts as they were last checked, so each checks first.

    fn ask(&mut self, question: Question, path: &str, at: Place, more: &str) -> Option<Vec<u8>> {
        if self.is_unchecked(path) {
            let checked = self.check(path);
            self.aside.extend(checked);
        }
        let answer = self.raw.ask(question, path, at, more).ok()?;
        (!answer.is_empty()).then_some(answer)
    }

    fn target(&self, read: &mut Reader<'_>) -> Option<Target> {
        let script = read.text();
        let range = read.range();
        match script.as_str() {
            "" => None,
            "@forge" => Some(Target {
                script: None,
                range,
            }),
            _ => self.texts.contains_key(&script).then_some(Target {
                script: Some(script),
                range,
            }),
        }
    }

    /// The comment above what is made at a place, or what is known about a part of Luau.
    fn documentation(&self, target: Option<&Target>, symbol: &str) -> String {
        let written = target.and_then(|target| {
            let text = match &target.script {
                Some(script) => self.text(script)?,
                None => &self.api,
            };
            // A target at the very start is a whole module.
            let whole = target.range == Range::default();
            Some(match whole {
                true => docs::comment_at_start(text),
                false => docs::comment_above(text, target.range.start.line as usize),
            })
        });
        match symbol.strip_prefix("@luau/global/") {
            Some(name) if target.is_none() => docs::of_luau(name).unwrap_or_default().to_owned(),
            _ => written.unwrap_or_default(),
        }
    }

    /// What can stand at a place.
    pub fn complete(&mut self, path: &str, at: Place) -> Completions {
        let text = self.text(path).unwrap_or_default();
        let line = text.lines().nth(at.line as usize).unwrap_or_default();
        let at = Place::new(at.line, at.column.min(line.len() as u32));
        let before = line.get(..at.column as usize).unwrap_or(line);
        let start = before.len() - docs::word_at_end(before).len();
        let range = Range {
            start: Place::new(at.line, start as u32),
            end: at,
        };
        if let Some(typed) = docs::open_require(before) {
            let list = self.modules_for(path);
            let start = Place::new(at.line, (before.len() - typed.len()) as u32);
            return Completions {
                range: Range { start, end: at },
                list,
            };
        }
        if self.hooks
            && before[..start].trim_end() == "function"
            && !before.starts_with([' ', '\t'])
        {
            let list = docs::hooks(text);
            return Completions { range, list };
        }
        let Some(bytes) = self.ask(Question::Complete, path, at, "") else {
            return Completions {
                range,
                list: Vec::new(),
            };
        };
        let mut read = Reader::new(&bytes);
        let _context = read.number();
        let mut list = read.list(|read| self.completion(read));
        list.sort_by(|a, b| a.label.cmp(&b.label));
        Completions { range, list }
    }

    fn completion(&self, read: &mut Reader<'_>) -> Completion {
        let label = read.text();
        let (kind, flags) = (read.number(), read.number());
        let has = |bit: u32| flags & bit != 0;
        let (insert, detail, symbol) = (read.text(), read.text(), read.text());
        let target = self.target(read);
        let function = has(1);
        let kind = match kind {
            0 if function => CompletionKind::Function,
            0 => CompletionKind::Field,
            1 if function => CompletionKind::Function,
            1 => CompletionKind::Name,
            2 | 8 => CompletionKind::Keyword,
            3 => CompletionKind::Text,
            4 => CompletionKind::Type,
            6 => CompletionKind::NewFunction,
            _ => CompletionKind::Module,
        };
        let mut insert = if insert.is_empty() {
            label.clone()
        } else {
            insert
        };
        let mut back = 0;
        if kind == CompletionKind::Function && (has(16) || has(32)) {
            insert += "()";
            back = usize::from(has(32));
        } else if kind == CompletionKind::NewFunction {
            // Between the head and the end.
            back = " end".len();
        }
        Completion {
            documentation: self.documentation(target.as_ref(), &symbol),
            label: match kind {
                CompletionKind::NewFunction => "function … end".to_owned(),
                _ => label,
            },
            kind,
            insert,
            back,
            detail,
            fits: has(4),
            deprecated: has(2),
            needs_colon: has(64),
        }
    }

    /// Every other script by the path that `require` finds it with.
    fn modules_for(&self, from: &str) -> Vec<Completion> {
        let others = self.texts.iter().filter(|(path, _)| *path != from);
        // A file without `return` at the end is no module.
        let modules = others.filter(|(_, text)| docs::returns(text));
        modules
            .map(|(path, text)| {
                let written = docs::path_from(from, path.trim_end_matches(".luau"));
                Completion {
                    label: written.clone(),
                    kind: CompletionKind::Module,
                    insert: written,
                    back: 0,
                    detail: path.clone(),
                    documentation: docs::comment_at_start(text),
                    fits: true,
                    deprecated: false,
                    needs_colon: false,
                }
            })
            .collect()
    }

    /// What is at a place: its type, and the comment where it is made.
    pub fn hover(&mut self, path: &str, at: Place) -> Option<Hover> {
        let bytes = self.ask(Question::Hover, path, at, "")?;
        let mut read = Reader::new(&bytes);
        let (range, text, symbol) = (read.range(), read.text(), read.text());
        let target = self.target(&mut read);
        Some(Hover {
            range,
            text,
            documentation: self.documentation(target.as_ref(), &symbol),
        })
    }

    /// The call that a place is in, with its parameters.
    pub fn signature(&mut self, path: &str, at: Place) -> Option<SignatureHelp> {
        let bytes = self.ask(Question::Signature, path, at, "")?;
        let mut read = Reader::new(&bytes);
        let (commas, symbol) = (read.number() as usize, read.text());
        let target = self.target(&mut read);
        let ways = read.list(|read| {
            let (text, endless) = (read.text(), read.number() == 1);
            let parameters = read.list(|read| (read.number() as usize, read.number() as usize));
            let last = parameters.len().checked_sub(1);
            let active = match commas < parameters.len() {
                true => Some(commas),
                false => last.filter(|_| endless),
            };
            Signature {
                text,
                parameters,
                active,
            }
        });
        Some(SignatureHelp {
            ways,
            documentation: self.documentation(target.as_ref(), &symbol),
        })
    }

    /// Where the thing at a place is made.
    pub fn definition(&mut self, path: &str, at: Place) -> Option<Target> {
        let bytes = self.ask(Question::Definition, path, at, "")?;
        self.target(&mut Reader::new(&bytes))
    }

    /// Everywhere the thing at a place stands, in all scripts.
    pub fn uses(&mut self, path: &str, at: Place) -> Vec<(String, Range)> {
        self.aside = self.check_all();
        let bytes = self.ask(Question::Uses, path, at, "");
        let bytes = bytes.unwrap_or_default();
        Reader::new(&bytes).list(|read| (read.text(), read.range()))
    }

    /// The places to change in a script so that a name is called otherwise, or why that cannot be.
    pub fn rename(&mut self, path: &str, at: Place, to: &str) -> Result<Vec<Range>, String> {
        let bytes = self.ask(Question::Rename, path, at, to);
        let bytes = bytes.ok_or("The script could not be read")?;
        let mut read = Reader::new(&bytes);
        let refused = read.text();
        match refused.is_empty() {
            true => Ok(read.list(Reader::range)),
            false => Err(refused),
        }
    }

    /// Every global name that scripts can use, with the entries of tables as `table.entry`.
    pub fn globals(&self) -> Vec<String> {
        self.raw.globals().unwrap_or_default()
    }

    /// What there is to say about a part of Luau, such as `math.floor`.
    pub fn about_luau(name: &str) -> Option<&'static str> {
        docs::of_luau(name)
    }
}

fn problem(read: &mut Reader<'_>) -> Problem {
    Problem {
        severity: match read.number() {
            0 => Severity::Syntax,
            1 => Severity::Type,
            2 => Severity::Warning,
            _ => Severity::Unused,
        },
        range: read.range(),
        code: read.text(),
        text: read.text(),
    }
}
