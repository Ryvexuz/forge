//! How agents and scripts outside of an open window work on the level in it.
//!
//! The window listens at a socket that is a file in a folder of the user, or on Windows at a pipe
//! that only this user can open, so that no port is open and no other user gets in. Its name comes
//! from the path of the level: whoever starts with the same level finds it, and everybody else works
//! on a copy of their own. Each line is one question or one answer, as JSON.

use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use foundation::json::{JsonValue, parse_json, to_json_compact};
use foundation::sha256::sha256_hex;
use level_screen::LevelScreen;
use level_screen::guests::Guest;
use level_screen::working::SLICE;
use reflect::command::{Loose, Refusal};

#[cfg_attr(windows, path = "door/pipe.rs")]
#[cfg_attr(not(windows), path = "door/socket.rs")]
mod way;

pub use way::folder;
use way::{Listener, Stream};

/// Changes with the questions and answers. Programs that differ in it do not talk to each other.
const VERSION: i64 = 1;
/// Longest question or answer. A level with ground is long.
const LONGEST: u64 = 256 << 20;
/// How long a guest waits while the person drags something.
const PATIENCE: Duration = Duration::from_secs(20);
/// A window that does not even greet in this time hangs.
const GREETING: Duration = Duration::from_secs(5);
/// At the same time.
const MOST: usize = 8;

fn door_of(folder: &Path, level: &Path) -> PathBuf {
    let level = level.canonicalize().unwrap_or_else(|_| level.to_owned());
    let name = sha256_hex(level.as_os_str().as_encoded_bytes());
    way::place(folder, &name[..16])
}

fn object<const N: usize>(fields: [(&str, JsonValue); N]) -> JsonValue {
    let fields = fields.map(|(name, value)| (name.to_owned(), value));
    JsonValue::Object(fields.into())
}

fn text(words: impl Into<String>) -> JsonValue {
    JsonValue::String(words.into())
}

fn ids(ids: &[u64]) -> JsonValue {
    let ids = ids.iter().filter_map(|&id| i64::try_from(id).ok());
    JsonValue::Array(ids.map(JsonValue::Int).collect())
}

fn ids_in(from: &JsonValue) -> Vec<u64> {
    let ids = from.get("chosen").and_then(JsonValue::as_array);
    let ids = ids.unwrap_or_default().iter();
    ids.filter_map(JsonValue::as_u64).collect()
}

fn refused(problem: &Refusal) -> JsonValue {
    object([
        ("refused", text(problem.kind())),
        ("why", text(problem.why())),
    ])
}

// --- In the window -----------------------------------------------------------

/// Something that a guest wants.
enum Wish {
    Came(u64),
    Left(u64),
    Asks {
        guest: u64,
        question: JsonValue,
        answer: Sender<String>,
        since: Instant,
    },
}

/// What a door has to do still.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rest {
    Nothing,
    /// Somebody waits until the person at the window is done.
    Waits,
    /// A script goes on as soon as the window has time.
    Works,
}

/// A script of a guest that is not done yet.
struct Works {
    guest: u64,
    who: &'static str,
    answer: Sender<String>,
}

/// The door of a level that is open in a window. It is closed when this is dropped.
pub struct Door {
    level: PathBuf,
    path: PathBuf,
    wishes: Receiver<Wish>,
    /// Those that have to wait until the person or a script is done.
    waits: VecDeque<Wish>,
    /// Whose script works on the level, and where its answer goes.
    works: Option<Works>,
    guests: BTreeMap<u64, Guest>,
    closed: Arc<AtomicBool>,
    /// Those that are connected, to send them away.
    streams: Arc<Mutex<BTreeMap<u64, Stream>>>,
}

impl Door {
    /// `wake` is called from another thread when [`Self::serve`] has something to do. `None` if
    /// another window has the same level open already.
    pub fn open(
        folder: &Path,
        level: &Path,
        wake: impl Fn() + Clone + Send + 'static,
    ) -> Result<Option<Self>, String> {
        let path = door_of(folder, level);
        let Some(listener) = Listener::open(folder, &path)? else {
            return Ok(None);
        };
        let (send, wishes) = channel();
        let closed = Arc::new(AtomicBool::new(false));
        let streams = Arc::new(Mutex::new(BTreeMap::new()));
        let (over, open) = (Arc::clone(&closed), Arc::clone(&streams));
        let listen = move || listen(&listener, &over, &open, &send, wake);
        std::thread::Builder::new()
            .name("studio door".to_owned())
            .spawn(listen)
            .map_err(|e| e.to_string())?;
        Ok(Some(Self {
            level: level.to_owned(),
            path,
            wishes,
            waits: VecDeque::new(),
            works: None,
            guests: BTreeMap::new(),
            closed,
            streams,
        }))
    }

    pub fn level(&self) -> &Path {
        &self.level
    }

    pub fn guests(&self) -> usize {
        self.guests.len()
    }

    /// Does what guests want, without keeping the window waiting for long. Says who has changed
    /// something here for the first time, and what is left to do.
    pub fn serve(&mut self, screen: &mut LevelScreen) -> (Vec<String>, Rest) {
        let mut new = Vec::new();
        self.waits.extend(self.wishes.try_iter());
        if let Some(works) = &self.works
            && (self.waits.iter()).any(|wish| matches!(wish, Wish::Left(id) if *id == works.guest))
        {
            screen.stop_script();
        }
        self.go_on(screen, &mut new);
        while self.works.is_none()
            && let Some(wish) = self.waits.pop_front()
        {
            match wish {
                Wish::Came(guest) => _ = self.guests.insert(guest, Guest::default()),
                Wish::Left(guest) => _ = self.guests.remove(&guest),
                Wish::Asks { since, .. } if screen.is_busy() && since.elapsed() < PATIENCE => {
                    self.waits.push_front(wish);
                    break;
                }
                Wish::Asks {
                    guest: id,
                    question,
                    answer,
                    ..
                } => {
                    let guest = self.guests.entry(id).or_default();
                    let (known, who) = (guest.has_changed(), who(&question));
                    if question.get("run").and_then(JsonValue::as_str) == Some("script.run") {
                        guest.chosen = ids_in(&question);
                        match screen.start_for_guest(guest, &inputs_in(&question), who) {
                            Ok(()) => {
                                let guest = id;
                                self.works = Some(Works { guest, who, answer });
                                self.go_on(screen, &mut new);
                            }
                            Err(problem) => tell(&answer, &refused(&problem)),
                        }
                        continue;
                    }
                    let words = answered(screen, guest, &question);
                    if !known && guest.has_changed() {
                        new.push(who.to_owned());
                    }
                    tell(&answer, &words);
                }
            }
        }
        screen.guests = self.guests.len();
        let rest = match (&self.works, self.waits.is_empty()) {
            (Some(_), _) => Rest::Works,
            (None, false) => Rest::Waits,
            (None, true) => Rest::Nothing,
        };
        (new, rest)
    }

    /// Goes on with the script of a guest.
    fn go_on(&mut self, screen: &mut LevelScreen, new: &mut Vec<String>) {
        let Some(works) = &self.works else {
            return;
        };
        let guest = self.guests.entry(works.guest).or_default();
        let known = guest.has_changed();
        let Some(done) = screen.go_on_for_guest(guest, Instant::now() + SLICE) else {
            return;
        };
        if !known && guest.has_changed() {
            new.push(works.who.to_owned());
        }
        tell(&works.answer, &said(done, guest));
        self.works = None;
    }
}

/// If the one who asked is gone, what was done stays as a step.
fn tell(answer: &Sender<String>, words: &JsonValue) {
    let words = to_json_compact(words);
    let _ = answer.send(words.unwrap_or_else(|_| "{}".to_owned()));
}

impl Drop for Door {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        // The other thread waits for somebody to come.
        way::close(&self.path);
        if let Ok(streams) = self.streams.lock() {
            for stream in streams.values() {
                stream.hang_up();
            }
        }
    }
}

fn listen(
    listener: &Listener,
    closed: &AtomicBool,
    open: &Arc<Mutex<BTreeMap<u64, Stream>>>,
    send: &Sender<Wish>,
    wake: impl Fn() + Clone + Send + 'static,
) {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    loop {
        let stream = listener.accept();
        if closed.load(Ordering::Acquire) {
            return;
        }
        let Ok(stream) = stream else {
            // Such as too many open files. It may get better.
            std::thread::sleep(Duration::from_millis(200));
            continue;
        };
        let guest = NEXT.fetch_add(1, Ordering::Relaxed);
        {
            let (Ok(mut open), Ok(copy)) = (open.lock(), stream.again()) else {
                continue;
            };
            if open.len() >= MOST {
                continue;
            }
            open.insert(guest, copy);
        }
        let (send, wake, open) = (send.clone(), wake.clone(), Arc::clone(open));
        let talk = move || {
            let _ = send.send(Wish::Came(guest));
            // When it hangs up, or does not talk as it should, it is over.
            let _ = talk(stream, guest, &send, &wake);
            let _ = send.send(Wish::Left(guest));
            wake();
            if let Ok(mut open) = open.lock() {
                open.remove(&guest);
            }
        };
        let thread = std::thread::Builder::new().name("studio guest".to_owned());
        let _ = thread.spawn(talk);
    }
}

/// Reads what a guest asks until it hangs up, which has to be noticed while a script of it runs. So
/// another thread writes the answers.
fn talk(stream: Stream, guest: u64, send: &Sender<Wish>, wake: &impl Fn()) -> std::io::Result<()> {
    let (answer, answers) = channel::<String>();
    let mut out = stream.again()?;
    // It asks one thing at a time.
    let waits = Arc::new(AtomicBool::new(false));
    let waited = Arc::clone(&waits);
    let write = move || {
        for words in answers {
            waited.store(false, Ordering::Release);
            if write_line(&mut out, &words).is_err() {
                // The reader ends as well then.
                out.hang_up();
                return;
            }
        }
    };
    std::thread::Builder::new()
        .name("studio answers".to_owned())
        .spawn(write)?;
    let gone = || std::io::Error::other("the window is closed");
    let mut lines = BufReader::new(stream);
    while let Some(question) = read_line(&mut lines)? {
        if waits.swap(true, Ordering::AcqRel) {
            return Err(std::io::Error::other("it does not wait for the answer"));
        }
        if question.get("hello").is_some() {
            let words = to_json_compact(&greeting()).unwrap_or_default();
            answer.send(words).map_err(|_| gone())?;
            continue;
        }
        let wish = Wish::Asks {
            guest,
            question,
            answer: answer.clone(),
            since: Instant::now(),
        };
        send.send(wish).map_err(|_| gone())?;
        wake();
    }
    Ok(())
}

fn greeting() -> JsonValue {
    let program = text(env!("CARGO_PKG_VERSION"));
    object([("hello", JsonValue::Int(VERSION)), ("program", program)])
}

fn read_line(from: &mut BufReader<Stream>) -> std::io::Result<Option<JsonValue>> {
    let mut line = Vec::new();
    from.take(LONGEST).read_until(b'\n', &mut line)?;
    if line.is_empty() {
        return Ok(None);
    }
    let words = std::str::from_utf8(&line).map_err(std::io::Error::other)?;
    let value = parse_json(words.trim_end());
    value
        .map(Some)
        .map_err(|problem| std::io::Error::other(problem.to_string()))
}

fn write_line(to: &mut Stream, words: &str) -> std::io::Result<()> {
    to.write_all(words.as_bytes())?;
    to.write_all(b"\n")
}

fn who(question: &JsonValue) -> &'static str {
    match question.get("who").and_then(JsonValue::as_str) {
        Some("script") => "script",
        _ => "agent",
    }
}

fn answered(screen: &mut LevelScreen, guest: &mut Guest, question: &JsonValue) -> JsonValue {
    let failed = |why: String| refused(&Refusal::Failed(why));
    if let Some(seen) = question.get("state").and_then(JsonValue::as_str) {
        return match screen.state() {
            Err(why) => failed(why),
            Ok(state) => match sha256_hex(state.as_bytes()) {
                stamp if stamp == seen => object([("same", JsonValue::Bool(true))]),
                stamp => object([("stamp", text(stamp)), ("state", text(state))]),
            },
        };
    }
    let Some(name) = question.get("run").and_then(JsonValue::as_str) else {
        return failed("that is no question".to_owned());
    };
    guest.chosen = ids_in(question);
    let done = screen.run_for_guest(guest, name, &inputs_in(question), who(question));
    said(done, guest)
}

fn inputs_in(question: &JsonValue) -> Loose {
    let inputs = question.get("inputs").map(Loose::from_json);
    inputs.unwrap_or_default()
}

fn said(done: Result<Loose, Refusal>, guest: &Guest) -> JsonValue {
    match done {
        Ok(answer) => object([("answer", answer.json()), ("chosen", ids(&guest.chosen))]),
        Err(problem) => refused(&problem),
    }
}

// --- Outside of it -----------------------------------------------------------

/// Why a window did not do something.
pub enum Trouble {
    Refused(Refusal),
    /// The window is closed, or its level.
    Gone,
}

/// The way to an open window.
pub struct Link {
    lines: BufReader<Stream>,
    who: &'static str,
    /// The state that the copy here has.
    stamp: String,
}

impl Link {
    /// To the window that has this level open, if there is one. `who` is `agent` or `script`.
    pub fn to(folder: &Path, level: &Path, who: &'static str) -> Option<Self> {
        let stream = Stream::connect(&door_of(folder, level)).ok()?;
        stream.set_patience(Some(GREETING)).ok()?;
        let mut link = Self {
            lines: BufReader::new(stream),
            who,
            stamp: String::new(),
        };
        let greeted = link.ask(&greeting()).ok()?;
        // A command may take long.
        link.lines.get_ref().set_patience(None).ok()?;
        (greeted == greeting()).then_some(link)
    }

    fn ask(&mut self, question: &JsonValue) -> Result<JsonValue, Trouble> {
        let words = to_json_compact(question);
        let words = words.map_err(|e| Trouble::Refused(Refusal::Inputs(e.to_string())))?;
        write_line(self.lines.get_mut(), &words).map_err(|_| Trouble::Gone)?;
        let answer = read_line(&mut self.lines).ok().flatten();
        let answer = answer.ok_or(Trouble::Gone)?;
        let why = answer.get("why").and_then(JsonValue::as_str);
        let why = why.unwrap_or_default().to_owned();
        match answer.get("refused").and_then(JsonValue::as_str) {
            None => Ok(answer),
            Some(kind) => Err(Trouble::Refused(match kind {
                "unknown" => Refusal::Unknown(why),
                "inputs" => Refusal::Inputs(why),
                "not_now" => Refusal::NotNow(why),
                _ => Refusal::Failed(why),
            })),
        }
    }

    /// Runs a command in the window. `chosen` is what it is for if it does not say so.
    pub fn run(
        &mut self,
        name: &str,
        inputs: &Loose,
        chosen: &mut Vec<u64>,
    ) -> Result<Loose, Trouble> {
        let answer = self.ask(&object([
            ("run", text(name)),
            ("inputs", inputs.json()),
            ("chosen", ids(chosen)),
            ("who", text(self.who)),
        ]))?;
        *chosen = ids_in(&answer);
        let answer = answer.get("answer").map(Loose::from_json);
        Ok(answer.unwrap_or_default())
    }

    /// Lets a copy of the level be as in the window.
    pub fn follow(&mut self, screen: &mut LevelScreen) -> Result<(), Trouble> {
        let answer = self.ask(&object([("state", text(self.stamp.as_str()))]))?;
        if let Some(state) = answer.get("state").and_then(JsonValue::as_str) {
            // If it does not work out, the next try begins anew.
            self.stamp.clear();
            let done = screen.follow(state);
            done.map_err(|why| Trouble::Refused(Refusal::Failed(why)))?;
            let stamp = answer.get("stamp").and_then(JsonValue::as_str);
            self.stamp = stamp.unwrap_or_default().to_owned();
        }
        Ok(())
    }
}
