//! Compressed pictures on the disk, so that the next start has them at once.
//!
//! A picture is named by a sum of what it was made from, so one that is found is never outdated,
//! and everything in the folder can be deleted at any time.

use crate::pack::{Care, Kind, Packed, pack};
use foundation::hash::sum128;
use std::collections::{BTreeSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

/// Raised whenever the same picture would be compressed in another way.
const VERSION: u32 = 2;
/// Bytes of pictures that wait to be compressed. They are in memory until then.
const WAITING: usize = 256 << 20;
/// How long nobody must have asked for a picture before work in the background goes on.
const CALM: Duration = Duration::from_secs(2);
/// It goes on after this time in any case, for some levels never stop loading.
const PATIENCE: Duration = Duration::from_secs(20);
/// After so many bytes were loaded, it is worth some milliseconds to give their memory back.
const MUCH: usize = 32 << 20;
const MARK: [u8; 4] = *b"PBLK";
/// Mark, version, kind, width, height, whether it is good, and a sum of the rest.
const HEAD: usize = 32;
const ENDING: &str = "blocks";
/// Bytes of all pictures together.
const ROOM: u64 = 2 << 30;
/// A picture that was used is noted once in this time, because that is a write.
const FRESH: Duration = Duration::from_secs(24 * 3600);

/// Names what a picture was made from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Sum([u64; 2]);

impl Sum {
    /// Its bytes, to make another sum of it with [`Self::of_all`].
    #[must_use]
    pub fn bytes(self) -> [u8; 16] {
        let [a, b] = self.0.map(u64::to_le_bytes);
        std::array::from_fn(|i| if i < 8 { a[i] } else { b[i - 8] })
    }

    /// For a picture of this size with these bytes, compressed as this kind.
    #[must_use]
    pub fn of(width: u32, height: u32, kind: Kind, bytes: &[u8]) -> Self {
        let about = u64::from(width) << 32 | u64::from(height);
        Self(sum128(bytes, [about, kind as u64]))
    }

    /// For something else that is made from all of these.
    #[must_use]
    pub fn of_all(parts: &[&[u8]]) -> Self {
        let sums = parts.iter().flat_map(|part| sum128(part, [0; 2]));
        let sums: Vec<u8> = sums.flat_map(u64::to_le_bytes).collect();
        // No picture is that large.
        Self(sum128(&sums, [u64::MAX; 2]))
    }
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut out = f.debug_struct("Store");
        out.field("places", &self.places).finish_non_exhaustive()
    }
}

/// Something for the thread in the background. Only that one writes: while a disk is busy, each
/// file can take a second, and nobody who loads a level should wait for it.
enum Job {
    Keep(Sum, Packed),
    /// The same for something that is no picture.
    Write(Sum, Vec<u8>),
    /// Compresses a picture, and shows the result to whoever asked for it.
    Make(Sum, Work, Done),
    /// Notes that this file was used.
    Used(PathBuf),
    /// Gives back the memory that loading has left between what is still in use.
    LetGo,
}

impl Job {
    /// Whether all that is left is to write something down.
    const fn is_done(&self) -> bool {
        !matches!(self, Self::Make(..) | Self::LetGo)
    }
}

type Work = Box<dyn FnOnce() -> Option<Packed> + Send>;
type Done = Box<dyn FnOnce(Packed) + Send>;

struct Waiting {
    job: Job,
    /// What it holds on to in memory.
    bytes: usize,
}

#[derive(Default)]
struct Queue {
    waiting: VecDeque<Waiting>,
    /// Of all that wait, and of the one that is being done.
    bytes: usize,
    /// Whether a thread goes through them.
    runs: bool,
    /// When somebody last asked for a picture.
    asked: Option<Instant>,
    /// Somebody waits for the end, so there is no point in waiting for a quiet moment.
    hurry: bool,
    /// Somebody wants to see things as they are first.
    held: bool,
    /// Bytes handed out since memory was given back last.
    handed: usize,
}

/// A folder with compressed pictures. It never grows beyond 2 GB: what was not used for the longest
/// time goes first.
pub struct Store {
    /// The first one that can be used is.
    places: Vec<PathBuf>,
    /// Pictures that came with a game. These folders are only read.
    given: Vec<PathBuf>,
    /// The names of all files that somebody wanted so far.
    wanted: Mutex<BTreeSet<String>>,
    folder: OnceLock<Option<PathBuf>>,
    room: u64,
    /// [`WAITING`], except in tests.
    most: usize,
    /// Bytes in the folder, once that is known.
    bytes: Mutex<Option<u64>>,
    later: Mutex<Queue>,
    changed: Condvar,
}

impl Store {
    /// Uses the first of these folders that is there or can be made. Nothing is read or written
    /// before the first picture. Without any folder, or when all of them fail, nothing is kept.
    #[must_use]
    pub fn new(places: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            places: places.into_iter().collect(),
            given: Vec::new(),
            wanted: Mutex::default(),
            folder: OnceLock::new(),
            room: ROOM,
            most: WAITING,
            bytes: Mutex::new(None),
            later: Mutex::default(),
            changed: Condvar::new(),
        }
    }

    /// Looks into this folder first, if it is there. Nothing in it is ever changed or deleted.
    #[must_use]
    pub fn with_given(mut self, folder: PathBuf) -> Self {
        if folder.is_dir() {
            self.given.push(folder);
        }
        self
    }

    /// Whether some pictures came with the game.
    #[must_use]
    pub const fn has_given(&self) -> bool {
        !self.given.is_empty()
    }

    fn given(&self, sum: Sum) -> Option<Packed> {
        let find = |folder: &PathBuf| read(&fs::read(folder.join(name(sum))).ok()?);
        self.given.iter().find_map(find)
    }

    /// A picture that came with the game, without the sizes that are longer than `most`. `sum` is
    /// that of the whole one, for a game brings no picture twice.
    #[must_use]
    pub fn given_within(&self, sum: Sum, most: u32) -> Option<Packed> {
        self.given(sum)?.within(most)
    }

    /// The files of all that was asked for so far, and how many of those are not there.
    /// Ask after [`Self::finish`].
    #[must_use]
    pub fn wanted(&self) -> (Vec<PathBuf>, usize) {
        let wanted = lock(&self.wanted);
        let folders = || self.given.iter().chain(&self.places);
        let find = |name: &String| {
            let mut paths = folders().map(|folder| folder.join(name));
            paths.find(|path| path.is_file())
        };
        let there: Vec<_> = wanted.iter().filter_map(find).collect();
        let missing = wanted.len() - there.len();
        (there, missing)
    }

    /// A compressed picture, see [`crate::pack`]. `sum` is that of its bytes.
    ///
    /// If it is not there yet, it is compressed quickly, while the caller waits. A thread in the
    /// background then does it again with more care, so that the next start has the better one.
    /// For all but small pictures, [`Self::get`] and [`Self::later`] keep nobody waiting.
    ///
    /// # Panics
    /// Like [`crate::pack`].
    #[must_use]
    pub fn picture(
        self: &Arc<Self>,
        sum: Sum,
        (width, height): (u32, u32),
        rgba: &[u8],
        kind: Kind,
    ) -> Packed {
        let packed = self.get(sum).unwrap_or_else(|| {
            let packed = pack(width, height, rgba, kind, Care::Quick);
            self.keep(sum, &packed);
            packed
        });
        if !packed.good && !self.places.is_empty() {
            let (bytes, rgba) = (rgba.len(), rgba.to_vec());
            let work = move || Some(pack(width, height, &rgba, kind, Care::Good));
            self.later(sum, bytes, work, drop);
        }
        packed
    }

    /// Compresses a picture in the background, writes it down, and hands it to `done` there. `work`
    /// does the compressing unless it finds that it cannot, and `bytes` is how much memory it holds
    /// on to.
    ///
    /// This starts once nobody has asked for a picture for two seconds, for loading a level needs
    /// the processor and the disk itself. If too much waits already or the same picture does,
    /// nothing happens, and the next start has to do it.
    pub fn later(
        self: &Arc<Self>,
        sum: Sum,
        bytes: usize,
        work: impl FnOnce() -> Option<Packed> + Send + 'static,
        done: impl FnOnce(Packed) + Send + 'static,
    ) {
        self.add(Job::Make(sum, Box::new(work), Box::new(done)), bytes);
    }

    /// Writes a picture down in the background. When that fails, for example because the disk is
    /// full or read-only, it has to be made again the next time, and nothing else is lost.
    pub fn keep(self: &Arc<Self>, sum: Sum, packed: &Packed) {
        if !self.places.is_empty() {
            self.add(Job::Keep(sum, packed.clone()), packed.bytes());
        }
    }

    /// Bytes that somebody gave to [`Self::write_down`] in this program or an earlier one, or that came
    /// with the game. They are whole, but may be from another version of the program that has given
    /// something else the same name.
    #[must_use]
    pub fn find(self: &Arc<Self>, sum: Sum) -> Option<Vec<u8>> {
        lock(&self.later).asked = Some(Instant::now());
        let name = other_name(sum);
        lock(&self.wanted).insert(name.clone());
        let mut folders = self.given.iter().chain(&self.places);
        let (path, file) = folders.find_map(|folder| {
            let path = folder.join(&name);
            let mut file = fs::read(&path).ok()?;
            let (body, sum) = file.split_last_chunk::<8>()?;
            let whole = sum_of(body) == u64::from_le_bytes(*sum);
            file.truncate(body.len());
            whole.then_some((path, file))
        })?;
        if self.places.iter().any(|place| path.starts_with(place)) {
            self.used(path);
        }
        self.gave(file.len());
        Some(file)
    }

    /// Writes something down in the background that is no picture, but is kept and thrown away with
    /// them, and comes with a game as they do.
    pub fn write_down(self: &Arc<Self>, sum: Sum, bytes: Vec<u8>) {
        if !self.places.is_empty() {
            let size = bytes.len();
            self.add(Job::Write(sum, bytes), size);
        }
    }

    /// Notes that this file is still used, once a day.
    fn used(self: &Arc<Self>, path: PathBuf) {
        let used = path.metadata().and_then(|about| about.modified());
        if used.is_ok_and(|at| at.elapsed().is_ok_and(|since| since > FRESH)) {
            self.add(Job::Used(path), 0);
        }
    }

    /// Notes that somebody got this many bytes. They go to the graphics card and are not needed after
    /// that, and once much was loaded, their memory goes back to the system in the next quiet moment.
    fn gave(self: &Arc<Self>, bytes: usize) {
        let mut later = lock(&self.later);
        later.handed += bytes;
        if later.handed >= MUCH {
            later.handed = 0;
            drop(later);
            self.add(Job::LetGo, 0);
        }
    }

    fn add(self: &Arc<Self>, job: Job, bytes: usize) {
        let mut later = lock(&self.later);
        if job.is_done() {
            // It is worth more than what is still to be made, of which the last has to go.
            while later.bytes + bytes > self.most
                && let Some(at) = later.waiting.iter().rposition(|it| !it.job.is_done())
            {
                later.bytes -= later.waiting.remove(at).map_or(0, |it| it.bytes);
            }
        }
        if later.bytes + bytes > self.most {
            return;
        }
        if let Job::Make(new, ..) = &job {
            let same = |it: &Waiting| matches!(&it.job, Job::Make(sum, ..) if sum == new);
            if later.waiting.iter().any(same) {
                return;
            }
        }
        if matches!(job, Job::LetGo) && later.waiting.iter().any(|it| matches!(it.job, Job::LetGo))
        {
            return;
        }
        later.bytes += bytes;
        later.waiting.push_back(Waiting { job, bytes });
        self.changed.notify_all();
        if !later.runs {
            let store = self.clone();
            later.runs = threads::spawn_beside("pictures", move || store.go_through()).is_ok();
        }
    }

    /// The next job, once it is quiet.
    fn next(self: &Arc<Self>) -> Option<Waiting> {
        let mut later = lock(&self.later);
        let since = Instant::now();
        let patient = |later: &Queue| later.held || since.elapsed() < PATIENCE;
        while !later.hurry && !later.waiting.is_empty() && patient(&later) {
            // Nobody is left who could let go.
            later.held &= Arc::strong_count(self) > 1;
            // What is finished must not pile up until there is no room for more.
            if !later.held
                && later.bytes > self.most / 2
                && later.waiting.iter().any(|it| it.job.is_done())
            {
                break;
            }
            let quiet = later.asked.map_or(CALM, |at| at.elapsed());
            let rest = CALM.saturating_sub(if later.held { Duration::ZERO } else { quiet });
            if rest.is_zero() {
                break;
            }
            let woken = self.changed.wait_timeout(later, rest);
            later = woken.unwrap_or_else(PoisonError::into_inner).0;
        }
        // The program may end soon, so what is finished comes first.
        let next = later.waiting.iter().position(|it| it.job.is_done());
        let next = next.unwrap_or(0);
        let next = later.waiting.remove(next);
        if next.is_none() {
            later.runs = false;
            self.changed.notify_all();
        }
        next
    }

    fn go_through(self: &Arc<Self>) {
        let mut let_go = false;
        while let Some(Waiting { job, bytes }) = self.next() {
            match job {
                Job::Keep(sum, packed) => {
                    let _ = self.put(sum, &packed);
                }
                Job::Write(sum, bytes) => {
                    let check = sum_of(&bytes).to_le_bytes();
                    let _ = self.put_file(&other_name(sum), &[&bytes, &check]);
                }
                Job::Make(sum, work, done) => {
                    let_go = true;
                    if let Some(packed) = work() {
                        let _ = self.put(sum, &packed);
                        done(packed);
                    }
                }
                Job::Used(path) => {
                    if let Ok(file) = OpenOptions::new().append(true).open(path) {
                        let _ = file.set_modified(SystemTime::now());
                    }
                }
                Job::LetGo => let_go = true,
            }
            lock(&self.later).bytes -= bytes;
        }
        if let_go {
            // Unpacked pictures leave large gaps, and so do those that a level was just loaded with.
            foundation::heap::give_back();
        }
    }

    /// Whether something is still being done in the background.
    #[must_use]
    pub fn is_busy(&self) -> bool {
        lock(&self.later).runs
    }

    /// Has nothing done in the background until this is called with `false`, or [`Self::finish`]. What
    /// is asked for waits, as far as there is room.
    pub fn hold(&self, holds: bool) {
        lock(&self.later).held = holds;
        self.changed.notify_all();
    }

    /// Has everything in the background done at once, and waits for it.
    pub fn finish(&self) {
        let mut later = lock(&self.later);
        later.hurry = true;
        self.changed.notify_all();
        let done = self.changed.wait_while(later, |later| later.runs);
        done.unwrap_or_else(PoisonError::into_inner).hurry = false;
    }

    /// Where to write. Makes the folder.
    fn folder(&self) -> Option<&Path> {
        let find = || self.places.iter().find(|place| ready(place)).cloned();
        self.folder.get_or_init(find).as_deref()
    }

    /// The picture with this sum, if it is there and whole.
    #[must_use]
    pub fn get(self: &Arc<Self>, sum: Sum) -> Option<Packed> {
        lock(&self.later).asked = Some(Instant::now());
        lock(&self.wanted).insert(name(sum));
        let given = self.given(sum);
        let found = given.or_else(|| self.get_own(sum))?;
        self.gave(found.bytes());
        Some(found)
    }

    /// The same without its largest sizes, which are not read either: of a whole picture with this
    /// width and height, `less` says how many to leave out. Also returns that width and height.
    #[must_use]
    pub fn part(
        self: &Arc<Self>,
        sum: Sum,
        less: impl Fn(u32, u32) -> u32,
    ) -> Option<(Packed, (u32, u32))> {
        lock(&self.later).asked = Some(Instant::now());
        lock(&self.wanted).insert(name(sum));
        let mut folders = self.given.iter().chain(&self.places);
        let found = folders.find_map(|folder| read_part(&folder.join(name(sum)), &less));
        if let Some((packed, _)) = &found {
            self.gave(packed.bytes());
        }
        found.or_else(|| {
            let packed = self.get(sum)?;
            let size = (packed.width, packed.height);
            Some((without(packed, less(size.0, size.1))?, size))
        })
    }

    fn get_own(self: &Arc<Self>, sum: Sum) -> Option<Packed> {
        self.places.iter().find_map(|place| {
            let path = place.join(name(sum));
            let bytes = fs::read(&path).ok()?;
            let Some(packed) = read(&bytes) else {
                // Damaged, or from another version. The next one takes its place.
                let _ = fs::remove_file(&path);
                return None;
            };
            self.used(path);
            Some(packed)
        })
    }

    fn put(&self, sum: Sum, packed: &Packed) -> io::Result<()> {
        let body = packed.levels.concat();
        self.put_file(&name(sum), &[&head_of(packed, &body), &body])
    }

    fn put_file(&self, name: &str, parts: &[&[u8]]) -> io::Result<()> {
        let Some(folder) = self.folder() else {
            return Ok(());
        };
        let path = folder.join(name);
        let mut known = lock(&self.bytes);
        let before = known.unwrap_or_else(|| files(folder).iter().map(|(_, size, _)| size).sum());
        let replaced = path.metadata().map_or(0, |about| about.len());
        write(&path, parts)?;
        let now = path.metadata().map_or(0, |about| about.len());
        let mut bytes = (before + now).saturating_sub(replaced);
        if bytes > self.room {
            bytes = self.make_room(folder);
        }
        *known = Some(bytes);
        Ok(())
    }

    /// Down to three quarters, so that this does not happen for every new picture. Returns the
    /// bytes that are left.
    fn make_room(&self, folder: &Path) -> u64 {
        let mut all = files(folder);
        // What somebody asked for may be asked for again, in another size.
        let wanted = lock(&self.wanted).clone();
        let kept = |path: &Path| {
            let name = path.file_name().and_then(|name| name.to_str());
            name.is_some_and(|name| wanted.contains(name))
        };
        all.sort_by_key(|(path, _, used)| (kept(path), *used));
        let mut bytes: u64 = all.iter().map(|(_, size, _)| size).sum();
        for (path, size, _) in all {
            if bytes <= self.room / 4 * 3 {
                break;
            }
            if fs::remove_file(path).is_ok() {
                bytes -= size;
            }
        }
        bytes
    }
}

fn name(Sum([a, b]): Sum) -> String {
    format!("{a:016x}{b:016x}.{ENDING}")
}

/// That of something else.
fn other_name(Sum([a, b]): Sum) -> String {
    format!("{a:016x}{b:016x}.made")
}

/// Makes a folder for pictures unless it is there. One that can only be read is fine, for its
/// pictures may be all that a game needs.
fn ready(folder: &Path) -> bool {
    let note = folder.join(".gitignore");
    // Git leaves out everything in here, and this note too.
    note.exists() || (fs::create_dir_all(folder).and_then(|()| fs::write(note, "*\n"))).is_ok()
}

/// The pictures in a folder with their size and when they were last used. Half written ones count.
fn files(folder: &Path) -> Vec<(PathBuf, u64, SystemTime)> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let ours = entries.filter_map(|entry| {
        let about = entry.metadata().ok().filter(fs::Metadata::is_file)?;
        let path = entry.path();
        let used = about.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        (path.extension()? != "gitignore").then_some((path, about.len(), used))
    });
    ours.collect()
}

fn sum_of(levels: &[u8]) -> u64 {
    sum128(levels, [0; 2])[0]
}

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a file says of its picture first.
struct Head {
    kind: Kind,
    width: u32,
    height: u32,
    good: bool,
    sum: u64,
}

impl Head {
    fn read(head: &[u8]) -> Option<Self> {
        let number =
            |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        if head[..4] != MARK || number(4) != VERSION {
            return None;
        }
        let head = Self {
            kind: *Kind::ALL.get(number(8) as usize)?,
            width: number(12),
            height: number(16),
            good: number(20) == 1,
            sum: u64::from(number(24)) | u64::from(number(28)) << 32,
        };
        // No card takes larger ones.
        (head.width.max(head.height) <= 1 << 15).then_some(head)
    }
}

fn without(packed: Packed, less: u32) -> Option<Packed> {
    let most = packed.width.max(packed.height) >> less;
    if less == 0 {
        Some(packed)
    } else {
        packed.within(most.max(1))
    }
}

/// The smaller sizes of a picture. Only the length of the file tells whether it is whole, for the sum
/// is one of all sizes. `None` if it is not there, or if all of it is asked for.
fn read_part(path: &Path, less: impl Fn(u32, u32) -> u32) -> Option<(Packed, (u32, u32))> {
    let mut file = File::open(path).ok()?;
    let mut head = [0; HEAD];
    file.read_exact(&mut head).ok()?;
    let head = Head::read(&head)?;
    let sizes: Vec<_> = Packed::sizes(head.kind, head.width, head.height).collect();
    let size = (head.width, head.height);
    let less = less(size.0, size.1) as usize;
    let whole: usize = sizes.iter().map(|(.., bytes)| bytes).sum();
    let long = file.metadata().ok()?.len();
    if less == 0 || less >= sizes.len() || long != (HEAD + whole) as u64 {
        return None;
    }
    let (skipped, rest) = sizes.split_at(less);
    let skipped: usize = skipped.iter().map(|(.., bytes)| bytes).sum();
    file.seek(SeekFrom::Current(skipped as i64)).ok()?;
    let mut levels = Vec::new();
    for (.., bytes) in rest {
        let mut level = vec![0; *bytes];
        file.read_exact(&mut level).ok()?;
        levels.push(level);
    }
    let (width, height, _) = rest[0];
    let packed = Packed {
        kind: head.kind,
        width,
        height,
        good: head.good,
        levels,
    };
    crate::pack::fits(width, height).then_some((packed, size))
}

fn read(file: &[u8]) -> Option<Packed> {
    let (head, body) = file.split_at_checked(HEAD)?;
    let head = Head::read(head)?;
    let (kind, width, height, good) = (head.kind, head.width, head.height, head.good);
    if head.sum != sum_of(body) {
        return None;
    }
    let mut rest = body;
    let mut levels = Vec::new();
    for (.., bytes) in Packed::sizes(kind, width, height) {
        let (level, after) = rest.split_at_checked(bytes)?;
        levels.push(level.to_vec());
        rest = after;
    }
    rest.is_empty().then_some(Packed {
        kind,
        width,
        height,
        good,
        levels,
    })
}

/// What comes before the levels of a picture in its file.
fn head_of(packed: &Packed, body: &[u8]) -> Vec<u8> {
    let mut file = Vec::with_capacity(HEAD);
    file.extend(MARK);
    let good = u32::from(packed.good);
    for number in [
        VERSION,
        packed.kind as u32,
        packed.width,
        packed.height,
        good,
    ] {
        file.extend(number.to_le_bytes());
    }
    file.extend(sum_of(body).to_le_bytes());
    file
}

/// Through a file of another name, so that nobody ever finds half of one.
fn write(path: &Path, parts: &[&[u8]]) -> io::Result<()> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let turn = COUNT.fetch_add(1, Ordering::Relaxed);
    let new = path.with_extension(format!("{}-{turn}.new", std::process::id()));
    let done = File::create(&new)
        .and_then(|mut to| parts.iter().try_for_each(|part| to.write_all(part)))
        .and_then(|()| fs::rename(&new, path));
    if done.is_err() {
        let _ = fs::remove_file(&new);
    }
    done
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
