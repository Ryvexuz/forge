//! Small pictures of the files that show, made on other threads.
//!
//! A picture belongs to the content of a file, by its check sum, and not to its path. So a file
//! that is moved or copied keeps its picture, and one that changes gets a new one. Memory is
//! bounded: what was not seen for the longest time goes first.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use asset_db::catalog::{Catalog, Entry};
use foundation::sha256::Sha256Hasher;
use gpu::GpuContext;
use studio_ui::controls::grid::Picture;
use studio_ui::egui::{ColorImage, TextureOptions};
use studio_ui::{Context, TextureHandle, vec2};

use crate::kinds::FileKind;
use crate::models::{Failed, Painter};
use crate::pictures::{self, Sum};
use crate::shrink::Small;

/// The longest side in pixels. Each file has one picture in the size that is needed.
const EDGES: [u16; 4] = [64, 128, 256, 512];
/// Memory for pictures on the graphics card.
const ROOM: usize = 128 * 1024 * 1024;
/// How many files to know the check sum of.
const KNOWN: usize = 50_000;
/// Threads that read image files.
const READERS: usize = 2;
/// Bytes to give to the graphics card in one frame.
const UPLOAD: usize = 2 * 1024 * 1024;
/// Models with their pictures and buffers.
const LARGEST_MODEL: u64 = 256 * 1024 * 1024;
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

#[derive(Clone, Debug, PartialEq)]
struct Job {
    path: String,
    uses: Vec<String>,
    stamp: u64,
    edge: u16,
    model: bool,
    /// If it is known already.
    sum: Option<Sum>,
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
    files: HashMap<String, Known>,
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
                state: Mutex::default(),
                more: Condvar::new(),
            }),
            made,
            results: Some(results),
            files: HashMap::new(),
            kept: HashMap::new(),
            bytes: 0,
            frame: 1,
            asked: Vec::new(),
            waiting: 0,
            has_card: false,
        }
    }

    /// The graphics card to draw models with. Until then they have no pictures.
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
        let fresh = known.stamp == stamp(catalog, entry);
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
        match FileKind::of(&entry.path) {
            FileKind::Picture => true,
            FileKind::Model => self.has_card && matches!(entry.extension(), "glb" | "gltf"),
            _ => false,
        }
    }

    /// Say once per frame which files show, the most urgent first. Nothing else is worked on.
    pub fn want<'a>(&mut self, catalog: &Catalog, files: impl Iterator<Item = (&'a Entry, f32)>) {
        self.frame += 1;
        let mut jobs: Vec<Job> = Vec::new();
        for (entry, pixels) in files {
            if !self.possible(entry) {
                continue;
            }
            let (edge, stamp) = (edge(pixels), stamp(catalog, entry));
            let known = (self.files.get(&entry.path)).filter(|known| known.stamp == stamp);
            let sum = match known.map(|known| &known.sum) {
                Some(Ok(sum)) if self.kept.contains_key(&(*sum, edge)) => continue,
                Some(Ok(sum)) => Some(*sum),
                Some(Err(_)) => continue,
                None => None,
            };
            let model = FileKind::of(&entry.path) == FileKind::Model;
            jobs.push(Job {
                path: entry.path.clone(),
                uses: if model {
                    entry.uses.clone()
                } else {
                    Vec::new()
                },
                stamp,
                edge,
                model,
                sum,
            });
        }
        self.waiting = jobs.len();
        if jobs != self.asked {
            self.asked.clone_from(&jobs);
            if let Some(results) = self.results.take_if(|_| !jobs.is_empty()) {
                self.start(&results);
            }
            self.shared.state().jobs = jobs;
            self.shared.more.notify_all();
        }
    }

    fn start(&self, results: &Sender<Made>) {
        for _ in 0..READERS {
            let (shared, results) = (self.shared.clone(), results.clone());
            std::thread::spawn(move || read_pictures(&shared, &results));
        }
        let (shared, results) = (self.shared.clone(), results.clone());
        std::thread::spawn(move || draw_models(&shared, &results));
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
        self.shared.state().quit = true;
        self.shared.more.notify_all();
    }
}

fn edge(pixels: f32) -> u16 {
    let fits = |edge: &u16| f32::from(*edge) >= pixels;
    EDGES.into_iter().find(fits).unwrap_or(EDGES[3])
}

fn stamp(catalog: &Catalog, entry: &Entry) -> u64 {
    let mut hasher = DefaultHasher::new();
    (entry.bytes, entry.modified).hash(&mut hasher);
    if FileKind::of(&entry.path) == FileKind::Model {
        for used in &entry.uses {
            (catalog.get(used).map(|used| (used.bytes, used.modified))).hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// Waits for work. `None` when `idle` is over or there is no more.
fn next(shared: &Shared, model: bool, idle: Option<Duration>) -> Result<Option<Job>, ()> {
    let until = idle.map(|idle| Instant::now() + idle);
    let mut state = shared.state();
    loop {
        if state.quit {
            return Err(());
        }
        if !model || state.card.is_some() {
            let State { jobs, busy, .. } = &mut *state;
            let fits = |job: &Job| job.model == model && !busy.contains(&job.path);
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

fn read_pictures(shared: &Shared, results: &Sender<Made>) {
    while let Ok(job) = next(shared, false, None) {
        let Some(job) = job else {
            continue;
        };
        let path = shared.root.join(&job.path);
        let sum = job.sum.map_or_else(|| careful(|| pictures::sum(&path)), Ok);
        let new = |sum: &Sum| !shared.state().have.contains(&(*sum, job.edge));
        let picture = (sum.as_ref().is_ok_and(new))
            .then(|| careful(|| pictures::small(&path, usize::from(job.edge))));
        let made = Made {
            path: job.path.clone(),
            stamp: job.stamp,
            edge: job.edge,
            sum,
            picture,
        };
        finish(shared, results, job, Some(made));
    }
}

fn draw_models(shared: &Shared, results: &Sender<Made>) {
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
        let sum = job
            .sum
            .map_or_else(|| careful(|| model_sum(shared, &job)), Ok);
        let new = |sum: &Sum| !shared.state().have.contains(&(*sum, job.edge));
        let mut picture = None;
        if sum.as_ref().is_ok_and(new) {
            let drawn = draw(shared, &mut painter, &job);
            if matches!(drawn, Err(Failed::Card)) {
                // Goes on with the next one, which the screen brings.
                painter = None;
                shared.state().card = None;
                finish(shared, results, job, None);
                continue;
            }
            picture = Some(drawn.map_err(|failed| match failed {
                Failed::Model(problem) => problem,
                Failed::Card => String::new(),
            }));
        }
        let made = Made {
            path: job.path.clone(),
            stamp: job.stamp,
            edge: job.edge,
            sum,
            picture,
        };
        finish(shared, results, job, Some(made));
        // The graphics card is for the 3D view first. This leaves it at least half of the time.
        std::thread::sleep(begin.elapsed().min(Duration::from_secs(1)));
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
        .unwrap_or_else(|_| Err(Failed::Model("the model cannot be read".to_owned())))
}

/// Of the file and everything it is made of.
fn model_sum(shared: &Shared, job: &Job) -> Result<Sum, String> {
    let files = || std::iter::once(&job.path).chain(&job.uses);
    let sizes = files().map(|path| shared.root.join(path).metadata().map_or(0, |it| it.len()));
    if sizes.sum::<u64>() > LARGEST_MODEL {
        return Err("the model is too large for a preview".to_owned());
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
