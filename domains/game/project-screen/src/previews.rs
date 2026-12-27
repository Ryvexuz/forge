//! Small pictures of the files that show, made on other threads.
//!
//! A picture belongs to the content of a file, by its check sum, and not to its path. So a file
//! that is moved or copied keeps its picture, and one that changes gets a new one. Memory is
//! bounded: what was not seen for the longest time goes first. Finished ones are also kept on the
//! disk by `shelf.rs`, for the next start.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use asset_db::catalog::{Catalog, Entry};
use foundation::sha256::Sha256Hasher;
use game_runtime::world::WORDS_FOLDER;
use gpu::GpuContext;
use studio_ui::controls::grid::Picture;
use studio_ui::egui::{ColorImage, TextureOptions};
use studio_ui::{Context, TextureHandle, vec2};

use crate::kinds::FileKind;
use crate::models::{Failed, Painter};
use crate::pictures::{self, Sum};
use crate::shelf::Shelf;
use crate::shrink::Small;
use crate::sounds;

/// The longest side in pixels. Each file has one picture in the size that is needed.
const EDGES: [u16; 4] = [64, 128, 256, 512];
/// Memory for pictures on the graphics card.
const ROOM: usize = 128 * 1024 * 1024;
/// How many files to know the check sum of.
const KNOWN: usize = 50_000;
/// Threads that read pictures and sounds.
const READERS: usize = 2;
/// Bytes to give to the graphics card in one frame.
const UPLOAD: usize = 2 * 1024 * 1024;
/// Models, levels and all others that are drawn, with everything they need.
const LARGEST: u64 = 256 * 1024 * 1024;
/// Without work for so long, the renderer lets go of its memory.
const IDLE: Duration = Duration::from_secs(10);

/// What is known of one file.
struct Known {
    /// Of the size and time of the file and of those it uses.
    stamp: u64,
    sum: Result<Sum, String>,
}

struct Kept {
    /// `None` if there cannot be one.
    texture: Option<TextureHandle>,
    bytes: usize,
    seen: Cell<u64>,
}

type Key = (Sum, u16);

/// How a file becomes a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    Picture,
    Sound,
    /// Drawn by the graphics card.
    Drawn,
}

fn way(entry: &Entry) -> Option<Way> {
    match FileKind::of(&entry.path) {
        FileKind::Picture => Some(Way::Picture),
        FileKind::Sound => Some(Way::Sound),
        FileKind::Model if !matches!(entry.extension(), "glb" | "gltf") => None,
        FileKind::Material if entry.extension() != "bsmat" => None,
        FileKind::Model
        | FileKind::Material
        | FileKind::Effect
        | FileKind::Decal
        | FileKind::Level
        | FileKind::Menu => Some(Way::Drawn),
        _ => None,
    }
}

/// What the picture of one file depends on.
#[derive(Clone, Debug, PartialEq)]
struct Depends {
    /// Files besides this one.
    uses: Arc<[String]>,
    /// Of the size and time of all of them. The same in every run of the program.
    stamp: u64,
}

impl Depends {
    fn new(catalog: &Catalog, entry: &Entry) -> Self {
        // As written down by Fowler, Noll and Vo.
        let mut stamp = 0xcbf2_9ce4_8422_2325_u64;
        let mut add = |bytes: &[u8]| {
            for byte in bytes {
                stamp = (stamp ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3);
            }
        };
        add(&entry.bytes.to_le_bytes());
        add(&entry.modified.to_le_bytes());
        let mut uses = Vec::new();
        if way(entry) == Some(Way::Drawn) {
            // What a level does and how it sounds does not show.
            let shows = |path: &str| {
                use FileKind::{Animation, Level, Menu, Script, Sound, SoundBank};
                let unseen = [Animation, Level, Menu, Script, Sound, SoundBank];
                !unseen.contains(&FileKind::of(path))
            };
            // A menu can show texts of the game.
            let texts = (catalog.inside(WORDS_FOLDER).iter())
                .filter(|_| FileKind::of(&entry.path) == FileKind::Menu)
                .filter(|file| FileKind::of(&file.path) == FileKind::Texts);
            for used in (catalog.everything_used_by(&[&entry.path]).into_iter()).chain(texts) {
                if used.path != entry.path && shows(&used.path) {
                    add(used.path.as_bytes());
                    add(&used.bytes.to_le_bytes());
                    add(&used.modified.to_le_bytes());
                    uses.push(used.path.clone());
                }
            }
        }
        Self {
            uses: uses.into(),
            stamp,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Job {
    path: String,
    depends: Depends,
    edge: u16,
    way: Way,
    /// If it is known already.
    sum: Option<Sum>,
    /// It is not on the disk, and has to be drawn.
    looked: bool,
}

struct Made {
    path: String,
    stamp: u64,
    edge: u16,
    sum: Result<Sum, String>,
    /// `None` if that content already has a picture.
    picture: Option<Result<Small, String>>,
}

#[derive(Default)]
struct State {
    /// The most urgent first.
    jobs: Vec<Job>,
    /// Paths that a thread works on.
    busy: HashSet<String>,
    have: HashSet<Key>,
    card: Option<Arc<GpuContext>>,
    quit: bool,
}

struct Shared {
    root: PathBuf,
    ctx: Context,
    shelf: Shelf,
    state: Mutex<State>,
    more: Condvar,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct Previews {
    shared: Arc<Shared>,
    made: Receiver<Made>,
    /// For the threads, until they start.
    results: Option<Sender<Made>>,
    /// The thread with the graphics card.
    drawing: Option<JoinHandle<()>>,
    files: HashMap<String, Known>,
    /// Of files that were asked for, until the project changes.
    depends: RefCell<HashMap<String, Depends>>,
    kept: HashMap<Key, Kept>,
    bytes: usize,
    frame: u64,
    asked: Vec<Job>,
    waiting: usize,
    has_card: bool,
}

impl Previews {
    pub fn new(ctx: &Context, root: &Path) -> Self {
        let (results, made) = channel();
        Self {
            shared: Arc::new(Shared {
                root: root.to_path_buf(),
                ctx: ctx.clone(),
                shelf: Shelf::new(root),
                state: Mutex::default(),
                more: Condvar::new(),
            }),
            made,
            results: Some(results),
            drawing: None,
            files: HashMap::new(),
            depends: RefCell::default(),
            kept: HashMap::new(),
            bytes: 0,
            frame: 1,
            asked: Vec::new(),
            waiting: 0,
            has_card: false,
        }
    }

    /// The graphics card to draw models, levels, effects and menus with. Until then they have no
    /// pictures.
    pub fn set_card(&mut self, card: &Arc<GpuContext>) {
        let mut state = self.shared.state();
        let known = state.card.as_ref().is_some_and(|it| Arc::ptr_eq(it, card));
        if !known && card.lost().is_none() {
            state.card = Some(card.clone());
            self.has_card = true;
            // Those that the last card could not do.
            self.asked.clear();
            self.shared.more.notify_all();
        }
    }

    /// Call this whenever the catalogue is another one.
    pub fn project_changed(&mut self) {
        self.depends.get_mut().clear();
    }

    fn depends(&self, catalog: &Catalog, entry: &Entry) -> Depends {
        let mut known = self.depends.borrow_mut();
        if let Some(known) = known.get(&entry.path) {
            return known.clone();
        }
        let new = Depends::new(catalog, entry);
        known.insert(entry.path.clone(), new.clone());
        new
    }

    /// Memory that the pictures take.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Whether pictures are being made.
    pub fn working(&self) -> bool {
        self.waiting > 0
    }

    /// The picture of a file with at least `pixels` on its longer side, or the best there is so
    /// far.
    pub fn picture(&self, catalog: &Catalog, entry: &Entry, pixels: f32) -> Picture {
        if !self.possible(entry) {
            return Picture::None;
        }
        let Some(known) = self.files.get(&entry.path) else {
            return Picture::Loading;
        };
        let fresh = known.stamp == self.depends(catalog, entry).stamp;
        let Ok(sum) = known.sum else {
            return if fresh {
                Picture::None
            } else {
                Picture::Loading
            };
        };
        let wanted = edge(pixels);
        // The right size, or else a larger or smaller one until that is there.
        let sizes = std::iter::once(wanted).chain(EDGES.into_iter().rev());
        let Some(kept) = sizes.filter_map(|edge| self.kept.get(&(sum, edge))).next() else {
            return Picture::Loading;
        };
        kept.seen.set(self.frame);
        match &kept.texture {
            Some(texture) => {
                let [width, height] = texture.resolution();
                Picture::Ready(texture.id(), vec2(width as f32, height as f32))
            }
            None if fresh => Picture::None,
            None => Picture::Loading,
        }
    }

    /// Whether a file may have a picture.
    fn possible(&self, entry: &Entry) -> bool {
        way(entry).is_some_and(|way| way != Way::Drawn || self.has_card)
    }

    /// Say once per frame which files show, the most urgent first. Nothing else is worked on.
    pub fn want<'a>(&mut self, catalog: &Catalog, files: impl Iterator<Item = (&'a Entry, f32)>) {
        self.frame += 1;
        let mut jobs: Vec<Job> = Vec::new();
        for (entry, pixels) in files {
            let Some(way) = way(entry).filter(|_| self.possible(entry)) else {
                continue;
            };
            let (edge, depends) = (edge(pixels), self.depends(catalog, entry));
            let known = self.files.get(&entry.path);
            let known = known.filter(|known| known.stamp == depends.stamp);
            let sum = match known.map(|known| &known.sum) {
                Some(Ok(sum)) if self.kept.contains_key(&(*sum, edge)) => continue,
                Some(Ok(sum)) => Some(*sum),
                Some(Err(_)) => continue,
                None => None,
            };
            jobs.push(Job {
                path: entry.path.clone(),
                depends,
                edge,
                way,
                sum,
                looked: false,
            });
        }
        self.waiting = jobs.len();
        if jobs != self.asked {
            self.asked.clone_from(&jobs);
            if let Some(results) = self.results.take_if(|_| !jobs.is_empty()) {
                self.drawing = Some(self.start(&results));
            }
            self.shared.state().jobs = jobs;
            self.shared.more.notify_all();
        }
    }

    fn start(&self, results: &Sender<Made>) -> JoinHandle<()> {
        for _ in 0..READERS {
            let (shared, results) = (self.shared.clone(), results.clone());
            let read = move || read_files(&shared, &results);
            threads::spawn_beside("preview files", read).expect("a thread for files");
        }
        let (shared, results) = (self.shared.clone(), results.clone());
        let draw = move || draw_files(&shared, &results);
        threads::spawn_beside("previews", draw).expect("a thread for previews")
    }

    /// Take over finished pictures, a few in each frame.
    pub fn update(&mut self, ctx: &Context) {
        let mut uploaded = 0;
        while uploaded < UPLOAD {
            let Ok(made) = self.made.try_recv() else {
                return;
            };
            // Whatever is still missing after this has to be asked for again.
            self.asked.clear();
            if let (Ok(sum), Some(picture)) = (&made.sum, made.picture) {
                let texture = picture.ok().map(|small| {
                    let image = ColorImage::from_rgba_unmultiplied(small.size, &small.rgba);
                    ctx.load_texture("preview", image, TextureOptions::LINEAR)
                });
                let bytes = texture.as_ref().map_or(64, TextureHandle::byte_size);
                uploaded += bytes;
                self.keep((*sum, made.edge), texture, bytes);
            }
            if self.files.len() >= KNOWN {
                self.files.clear();
            }
            let known = Known {
                stamp: made.stamp,
                sum: made.sum,
            };
            self.files.insert(made.path, known);
        }
        ctx.request_repaint();
    }

    fn keep(&mut self, key: Key, texture: Option<TextureHandle>, bytes: usize) {
        let seen = Cell::new(self.frame);
        let new = Kept {
            texture,
            bytes,
            seen,
        };
        self.bytes += bytes;
        if let Some(old) = self.kept.insert(key, new) {
            self.bytes -= old.bytes;
        }
        self.shared.state().have.insert(key);
        if self.bytes > ROOM {
            self.make_room();
        }
    }

    /// Forget what was not seen for the longest time, down to three quarters, so that this
    /// does not happen for every new picture. What shows now always stays.
    fn make_room(&mut self) {
        let mut old: Vec<(u64, Key)> = (self.kept.iter())
            .map(|(key, kept)| (kept.seen.get(), *key))
            .filter(|(seen, _)| seen + 2 < self.frame)
            .collect();
        old.sort_unstable();
        let mut state = self.shared.state();
        for (_, key) in old {
            if self.bytes <= ROOM / 4 * 3 {
                break;
            }
            if let Some(kept) = self.kept.remove(&key) {
                self.bytes -= kept.bytes;
                state.have.remove(&key);
            }
        }
    }

    /// Files that were moved keep their pictures without being read again.
    pub fn moved(&mut self, moved: &[(String, String)]) {
        let known: Vec<_> = (moved.iter())
            .filter_map(|(from, to)| Some((to.clone(), self.files.remove(from)?)))
            .collect();
        self.files.extend(known);
    }
}

impl Drop for Previews {
    fn drop(&mut self) {
        let mut state = self.shared.state();
        state.quit = true;
        state.card = None;
        drop(state);
        self.shared.more.notify_all();
        // The program may end right after this, and a driver that goes while a thread still uses it
        // crashes. It has one picture to finish at most.
        if let Some(drawing) = self.drawing.take() {
            let _ = drawing.join();
        }
    }
}

fn edge(pixels: f32) -> u16 {
    let fits = |edge: &u16| f32::from(*edge) >= pixels;
    EDGES.into_iter().find(fits).unwrap_or(EDGES[3])
}

/// Waits for work. `None` when `idle` is over or there is no more.
fn next(shared: &Shared, drawing: bool, idle: Option<Duration>) -> Result<Option<Job>, ()> {
    let until = idle.map(|idle| Instant::now() + idle);
    let mut state = shared.state();
    loop {
        if state.quit {
            return Err(());
        }
        if !drawing || state.card.is_some() {
            let State { jobs, busy, .. } = &mut *state;
            let fits = |job: &Job| job.looked == drawing && !busy.contains(&job.path);
            if let Some(at) = jobs.iter().position(fits) {
                let job = jobs.remove(at);
                busy.insert(job.path.clone());
                return Ok(Some(job));
            }
        }
        state = match until {
            None => (shared.more.wait(state)).unwrap_or_else(PoisonError::into_inner),
            Some(until) => {
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Ok(None);
                }
                let waited = shared.more.wait_timeout(state, left);
                waited.unwrap_or_else(PoisonError::into_inner).0
            }
        };
    }
}

/// A broken file may make a reader panic. That is a file without a preview, and nothing else.
fn careful<T>(work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
        .unwrap_or_else(|_| Err("the file cannot be read".to_owned()))
}

fn finish(shared: &Shared, results: &Sender<Made>, job: Job, made: Option<Made>) {
    shared.state().busy.remove(&job.path);
    if let Some(made) = made {
        let _ = results.send(made);
        shared.ctx.request_repaint();
    }
    // Another size of the same file may wait for this one.
    shared.more.notify_all();
}

/// Reads pictures and sounds, and looks for all others on the disk. What is not there goes on to
/// the thread that draws.
fn read_files(shared: &Shared, results: &Sender<Made>) {
    while let Ok(job) = next(shared, false, None) {
        let Some(job) = job else {
            continue;
        };
        let stamp = job.depends.stamp;
        let known = job.sum.or_else(|| shared.shelf.sum(&job.path, stamp));
        let sum = known.map_or_else(|| careful(|| sum_of(shared, &job)), Ok);
        if let Ok(sum) = &sum {
            shared.shelf.learn(&job.path, stamp, sum);
        }
        let missing = |sum: &&Sum| !shared.state().have.contains(&(**sum, job.edge));
        let mut picture = None;
        if let Some(sum) = sum.as_ref().ok().filter(missing) {
            picture = shared.shelf.get(sum, job.edge).map(Ok);
            if picture.is_none() {
                let (path, edge) = (shared.root.join(&job.path), usize::from(job.edge));
                let made = match job.way {
                    Way::Picture => careful(|| pictures::small(&path, edge)),
                    Way::Sound => careful(|| sounds::small(&path, edge)),
                    Way::Drawn => {
                        let mut state = shared.state();
                        state.busy.remove(&job.path);
                        let job = Job {
                            sum: Some(*sum),
                            looked: true,
                            ..job
                        };
                        state.jobs.insert(0, job);
                        drop(state);
                        shared.more.notify_all();
                        continue;
                    }
                };
                keep(shared, sum, job.edge, &made);
                picture = Some(made);
            }
        }
        let made = Made {
            path: job.path.clone(),
            stamp,
            edge: job.edge,
            sum,
            picture,
        };
        finish(shared, results, job, Some(made));
    }
}

/// For the next start. A file that has no picture today may have one with the next version.
fn keep(shared: &Shared, sum: &Sum, edge: u16, made: &Result<Small, String>) {
    if let Ok(small) = made {
        shared.shelf.put(sum, edge, small);
    }
}

fn draw_files(shared: &Shared, results: &Sender<Made>) {
    let mut painter: Option<Painter> = None;
    loop {
        let job = match next(shared, true, painter.as_ref().map(|_| IDLE)) {
            Ok(Some(job)) => job,
            Ok(None) => {
                painter = None;
                continue;
            }
            Err(()) => return,
        };
        let begin = Instant::now();
        // The reader knew it, or this would not be here.
        let sum = job.sum.ok_or_else(String::new);
        let new = |sum: &&Sum| !shared.state().have.contains(&(**sum, job.edge));
        let mut picture = None;
        if let Some(sum) = sum.as_ref().ok().filter(new) {
            let drawn = draw(shared, &mut painter, &job);
            if matches!(drawn, Err(Failed::Card)) {
                // Goes on with the next one, which the screen brings.
                painter = None;
                shared.state().card = None;
                finish(shared, results, job, None);
                continue;
            }
            let made = drawn.map_err(|failed| match failed {
                Failed::File(problem) => problem,
                Failed::Card => String::new(),
            });
            keep(shared, sum, job.edge, &made);
            picture = Some(made);
        }
        let made = Made {
            path: job.path.clone(),
            stamp: job.depends.stamp,
            edge: job.edge,
            sum,
            picture,
        };
        finish(shared, results, job, Some(made));
        // The graphics card is for the 3D view first. This leaves it at least half of the time.
        let rest = begin.elapsed().min(Duration::from_secs(1));
        let waited = (shared.more).wait_timeout_while(shared.state(), rest, |state| !state.quit);
        drop(waited);
    }
}

fn draw(shared: &Shared, painter: &mut Option<Painter>, job: &Job) -> Result<Small, Failed> {
    let card = shared.state().card.clone().ok_or(Failed::Card)?;
    let painter = match painter {
        Some(painter) => painter,
        none => none.insert(Painter::new(card)?),
    };
    let work = || painter.small(&shared.root, &job.path, usize::from(job.edge));
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
        .unwrap_or_else(|_| Err(Failed::File("the file cannot be read".to_owned())))
}

/// Of the file, and of everything else that shows in its picture.
fn sum_of(shared: &Shared, job: &Job) -> Result<Sum, String> {
    if job.way != Way::Drawn {
        return pictures::sum(&shared.root.join(&job.path));
    }
    let files = || std::iter::once(&job.path).chain(job.depends.uses.iter());
    let sizes = files().map(|path| shared.root.join(path).metadata().map_or(0, |it| it.len()));
    if sizes.sum::<u64>() > LARGEST {
        return Err("the file needs too much for a preview".to_owned());
    }
    let mut all = Sha256Hasher::new();
    for path in files() {
        // One that is missing changes the picture as well.
        match pictures::sum(&shared.root.join(path)) {
            Ok(sum) => all.update(&sum),
            Err(_) => all.update(b"missing"),
        }
    }
    Ok(all.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_is_bounded_and_what_shows_stays() {
        let ctx = Context::default();
        let mut previews = Previews::new(&ctx, Path::new(""));
        let key = |n: u8| ([n; 32], 256);
        const EACH: usize = ROOM / 10;
        for n in 0..200 {
            previews.frame += 1;
            // The first one shows all the time.
            if let Some(first) = previews.kept.get(&key(0)) {
                first.seen.set(previews.frame);
            }
            previews.keep(key(n), None, EACH);
            assert!(previews.bytes <= ROOM, "{} bytes", previews.bytes);
            let kept: usize = previews.kept.values().map(|kept| kept.bytes).sum();
            assert_eq!(kept, previews.bytes);
            assert_eq!(previews.shared.state().have.len(), previews.kept.len());
        }
        assert!(previews.kept.contains_key(&key(0)));
        assert!(previews.kept.contains_key(&key(199)));
        assert!(!previews.kept.contains_key(&key(1)));
    }
}
