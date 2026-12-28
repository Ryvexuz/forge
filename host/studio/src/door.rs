//! How agents and scripts outside of an open window work on the level in it.
//!
//! The window listens at a socket that is a file in a folder of the user, so that no port is open
//! and no other user gets in. Its name comes from the path of the level: whoever starts with the
//! same level finds it, and everybody else works on a copy of their own. Each line is one question
//! or one answer, as JSON. Systems without such sockets have no door, and everybody has a copy.

use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::{
    collections::BTreeMap,
    io::{BufRead as _, BufReader, Read as _, Write as _},
    os::unix::fs::{DirBuilderExt as _, PermissionsExt as _},
    os::unix::net::{UnixListener, UnixStream},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use foundation::json::{JsonValue, parse_json, to_json_compact};
use foundation::sha256::sha256_hex;
use level_screen::LevelScreen;
#[cfg(unix)]
use level_screen::guests::Guest;
use reflect::command::{Loose, Refusal};

/// Changes with the questions and answers. Programs that differ in it do not talk to each other.
const VERSION: i64 = 1;
/// Longest question or answer. A level with ground is long.
#[cfg(unix)]
const LONGEST: u64 = 256 << 20;
/// How long a guest waits while the person drags something.
#[cfg(unix)]
const PATIENCE: Duration = Duration::from_secs(20);
/// A window that does not even greet in this time hangs.
#[cfg(unix)]
const GREETING: Duration = Duration::from_secs(5);
/// At the same time.
#[cfg(unix)]
const MOST: usize = 8;

/// Where the doors of this user are: a folder that nobody else can look into.
pub fn folder() -> Option<PathBuf> {
    let own = match cfg!(target_os = "macos") {
        true => std::env::var_os("TMPDIR"),
        false => std::env::var_os("XDG_RUNTIME_DIR"),
    };
    let own = own.map(PathBuf::from).filter(|own| own.is_absolute());
    own.map(|own| own.join("forge-studio"))
}

#[cfg(unix)]
fn door_of(folder: &Path, level: &Path) -> PathBuf {
    let level = level.canonicalize().unwrap_or_else(|_| level.to_owned());
    let name = sha256_hex(level.as_os_str().as_encoded_bytes());
    folder.join(&name[..16])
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
#[cfg(unix)]
enum Wish {
    Came(u64),
    Left(u64),
    Asks {
        guest: u64,
        question: JsonValue,
        answer: SyncSender<String>,
        since: Instant,
    },
}

/// The door of a level that is open in a window. It is closed when this is dropped.
#[cfg(unix)]
pub struct Door {
    level: PathBuf,
    path: PathBuf,
    wishes: Receiver<Wish>,
    /// One that has to wait until the person is done.
    waits: Option<Wish>,
    guests: BTreeMap<u64, Guest>,
    closed: Arc<AtomicBool>,
    /// Those that are connected, to send them away.
    streams: Arc<Mutex<BTreeMap<u64, UnixStream>>>,
}

#[cfg(unix)]
impl Door {
    /// `wake` is called from another thread when [`Self::serve`] has something to do. `None` if
    /// another window has the same level open already.
    pub fn open(
        folder: &Path,
        level: &Path,
        wake: impl Fn() + Clone + Send + 'static,
    ) -> Result<Option<Self>, String> {
        let shown = |e: std::io::Error| format!("{}: {e}", folder.display());
        let made = std::fs::DirBuilder::new().mode(0o700).create(folder);
        if let Err(problem) = made
            && problem.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(shown(problem));
        }
        let own = folder.symlink_metadata().map_err(shown)?;
        if !own.is_dir() || own.permissions().mode() & 0o077 != 0 {
            return Err(format!("{}: others can get into it", folder.display()));
        }
        let path = door_of(folder, level);
        if path.symlink_metadata().is_ok() {
            if UnixStream::connect(&path).is_ok() {
                return Ok(None);
            }
            // From a window that did not end well.
            std::fs::remove_file(&path).map_err(shown)?;
        }
        let listener = UnixListener::bind(&path).map_err(shown)?;
        let (send, wishes) = channel();
        let closed = Arc::new(AtomicBool::new(false));
        let streams = Arc::new(Mutex::new(BTreeMap::new()));
        let (over, open) = (Arc::clone(&closed), Arc::clone(&streams));
        let listen = move || listen(&listener, &over, &open, &send, wake);
        std::thread::Builder::new()
            .name("studio door".to_owned())
            .spawn(listen)
            .map_err(shown)?;
        Ok(Some(Self {
            level: level.to_owned(),
            path,
            wishes,
            waits: None,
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

    /// Does what guests want. Says who has changed something here for the first time, and whether
    /// somebody has to wait for the person at the window.
    pub fn serve(&mut self, screen: &mut LevelScreen) -> (Vec<String>, bool) {
        let mut new = Vec::new();
        while let Some(wish) = self.waits.take().or_else(|| self.wishes.try_recv().ok()) {
            match wish {
                Wish::Came(guest) => _ = self.guests.insert(guest, Guest::default()),
                Wish::Left(guest) => _ = self.guests.remove(&guest),
                Wish::Asks { since, .. } if screen.is_busy() && since.elapsed() < PATIENCE => {
                    self.waits = Some(wish);
                    break;
                }
                Wish::Asks {
                    guest,
                    question,
                    answer,
                    ..
                } => {
                    let guest = self.guests.entry(guest).or_default();
                    let (known, who) = (guest.has_changed(), who(&question));
                    let words = answered(screen, guest, &question);
                    if !known && guest.has_changed() {
                        new.push(who.to_owned());
                    }
                    let words = to_json_compact(&words);
                    // If it is gone, what it did stays as a step.
                    let _ = answer.send(words.unwrap_or_else(|_| "{}".to_owned()));
                }
            }
        }
        screen.guests = self.guests.len();
        (new, self.waits.is_some())
    }
}

#[cfg(unix)]
impl Drop for Door {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        // The other thread waits for somebody to come.
        let _ = UnixStream::connect(&self.path);
        let _ = std::fs::remove_file(&self.path);
        if let Ok(streams) = self.streams.lock() {
            for stream in streams.values() {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        }
    }
}

#[cfg(unix)]
fn listen(
    listener: &UnixListener,
    closed: &AtomicBool,
    open: &Arc<Mutex<BTreeMap<u64, UnixStream>>>,
    send: &Sender<Wish>,
    wake: impl Fn() + Clone + Send + 'static,
) {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    for stream in listener.incoming() {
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
            let (Ok(mut open), Ok(copy)) = (open.lock(), stream.try_clone()) else {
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

#[cfg(unix)]
fn talk(
    stream: UnixStream,
    guest: u64,
    send: &Sender<Wish>,
    wake: &impl Fn(),
) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream);
    while let Some(question) = read_line(&mut lines)? {
        let words = match question.get("hello") {
            Some(_) => to_json_compact(&greeting()).unwrap_or_default(),
            None => {
                let (answer, wait) = sync_channel(1);
                let since = Instant::now();
                let wish = Wish::Asks {
                    guest,
                    question,
                    answer,
                    since,
                };
                let gone = |_| std::io::Error::other("the window is closed");
                send.send(wish).map_err(|_| gone(()))?;
                wake();
                wait.recv().map_err(|_| gone(()))?
            }
        };
        write_line(lines.get_mut(), &words)?;
    }
    Ok(())
}

fn greeting() -> JsonValue {
    let program = text(env!("CARGO_PKG_VERSION"));
    object([("hello", JsonValue::Int(VERSION)), ("program", program)])
}

#[cfg(unix)]
fn read_line(from: &mut BufReader<UnixStream>) -> std::io::Result<Option<JsonValue>> {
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

#[cfg(unix)]
fn write_line(to: &mut UnixStream, words: &str) -> std::io::Result<()> {
    to.write_all(words.as_bytes())?;
    to.write_all(b"\n")
}

#[cfg(unix)]
fn who(question: &JsonValue) -> &'static str {
    match question.get("who").and_then(JsonValue::as_str) {
        Some("script") => "script",
        _ => "agent",
    }
}

#[cfg(unix)]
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
    let inputs = question.get("inputs").map(Loose::from_json);
    let inputs = inputs.unwrap_or_default();
    match screen.run_for_guest(guest, name, &inputs, who(question)) {
        Ok(answer) => object([("answer", answer.json()), ("chosen", ids(&guest.chosen))]),
        Err(problem) => refused(&problem),
    }
}

/// There are no doors on this system.
#[cfg(not(unix))]
pub enum Door {}

#[cfg(not(unix))]
impl Door {
    pub fn open(
        _folder: &Path,
        _level: &Path,
        _wake: impl Fn() + Clone + Send + 'static,
    ) -> Result<Option<Self>, String> {
        Ok(None)
    }

    pub fn level(&self) -> &Path {
        match *self {}
    }

    pub fn guests(&self) -> usize {
        match *self {}
    }

    pub fn serve(&mut self, _screen: &mut LevelScreen) -> (Vec<String>, bool) {
        match *self {}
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
    #[cfg(unix)]
    lines: BufReader<UnixStream>,
    #[cfg(not(unix))]
    none: std::convert::Infallible,
    who: &'static str,
    /// The state that the copy here has.
    stamp: String,
}

impl Link {
    /// To the window that has this level open, if there is one. `who` is `agent` or `script`.
    pub fn to(folder: &Path, level: &Path, who: &'static str) -> Option<Self> {
        #[cfg(unix)]
        {
            let stream = UnixStream::connect(door_of(folder, level)).ok()?;
            stream.set_read_timeout(Some(GREETING)).ok()?;
            let mut link = Self {
                lines: BufReader::new(stream),
                who,
                stamp: String::new(),
            };
            let greeted = link.ask(&greeting()).ok()?;
            // A command may take long.
            link.lines.get_ref().set_read_timeout(None).ok()?;
            (greeted == greeting()).then_some(link)
        }
        #[cfg(not(unix))]
        {
            let _ = (folder, level, who);
            None
        }
    }

    #[cfg(unix)]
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

    #[cfg(not(unix))]
    fn ask(&mut self, _question: &JsonValue) -> Result<JsonValue, Trouble> {
        match self.none {}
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
