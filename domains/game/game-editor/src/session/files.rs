//! The files of a level: read away from the window's thread, and read again
//! when another program changes them.

use foundation::file_bytes::FileBytes;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use asset_db::catalog::resolve_uri;
use foundation::native::resolve_under_root;
use foundation::sha256::sha256_hex;
use game_runtime::world::Model;
use live_link::level_document::{Asset, AssetKind};

use crate::level_edit::{Joints, ModelShape};

/// Time between two looks for changed files.
const LOOK_EVERY: Duration = Duration::from_millis(500);

/// Tells one version of a file from the next without reading it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
    bytes: u64,
    modified: Option<SystemTime>,
}

impl Stamp {
    /// `None` if there is no such file.
    pub fn of(path: &Path) -> Option<Self> {
        let found = fs::metadata(path).ok().filter(fs::Metadata::is_file)?;
        Some(Self {
            bytes: found.len(),
            modified: found.modified().ok(),
        })
    }
}

type Stamps = BTreeMap<String, Option<Stamp>>;

/// A model ready to be drawn, clicked and played.
#[derive(Clone)]
pub(super) struct Ready {
    pub model: Arc<Model>,
    /// `None` if the model has no triangles.
    pub shape: Option<Arc<ModelShape>>,
    pub joints: Arc<Joints>,
    /// SHA-256 of its file, if it needs no others.
    pub alone: Option<String>,
}

struct Read {
    /// Every file that was read, as it was before.
    stamps: Stamps,
    result: Result<Ready, String>,
}

enum Job {
    Read(String),
    /// A file that is wanted as it is.
    Bytes(AssetKind, String),
    Look(BTreeSet<String>),
}

enum Done {
    Read(String, Read),
    Bytes(String, Option<Stamp>, Result<FileBytes, String>),
    Looked(Stamps),
}

#[derive(Default)]
struct Slot {
    reading: bool,
    /// The files it was made of. Empty before the first time.
    stamps: Stamps,
    ready: Option<Ready>,
    problem: Option<String>,
}

/// A file that is wanted as it is.
#[derive(Default)]
struct Plain {
    reading: bool,
    /// Whether it was read at all, and which version of it.
    read: Option<Option<Stamp>>,
    file: Option<FileBytes>,
    problem: Option<String>,
}

/// What is known about the files of one project folder.
pub(super) struct Files {
    root: PathBuf,
    jobs: Sender<Job>,
    done: Receiver<Done>,
    models: BTreeMap<String, Slot>,
    /// The pictures of the sky and of the ground. Others are dropped, because they can be large.
    pictures: BTreeMap<String, Plain>,
    /// All files of the level as they were at the last look.
    seen: Stamps,
    looking: bool,
    /// Files were changed after the last look began.
    again: bool,
    next_look: Instant,
    /// Table entries that were true for a version of a file.
    checked: BTreeMap<String, (Stamp, Asset)>,
}

impl Files {
    pub fn new(root: PathBuf) -> Self {
        let (jobs, queue) = channel();
        let (results, done) = channel();
        let queue = Arc::new(Mutex::new(queue));
        let held = Arc::<Held>::default();
        let cores = std::thread::available_parallelism().map_or(2, usize::from);
        for _ in 0..(cores / 2).clamp(1, 4) {
            let (root, queue, results) = (root.clone(), queue.clone(), results.clone());
            let held = held.clone();
            // They end when `Files` is dropped, because that closes the queue.
            let thread = threads::spawn_beside("project files", move || {
                loop {
                    let next = queue.lock().unwrap_or_else(PoisonError::into_inner).recv();
                    let Ok(job) = next else { return };
                    if results.send(run(&root, &held, job)).is_err() {
                        return;
                    }
                }
            });
            thread.expect("a thread for files");
        }
        Self {
            root,
            jobs,
            done,
            models: BTreeMap::new(),
            pictures: BTreeMap::new(),
            seen: Stamps::new(),
            looking: false,
            again: false,
            next_look: Instant::now(),
            checked: BTreeMap::new(),
        }
    }

    pub fn model(&self, path: &str) -> Option<&Ready> {
        self.models.get(path)?.ready.as_ref()
    }

    /// What is wrong with a file of the level.
    pub fn problem(&self, path: &str) -> Option<&str> {
        if let Some(problem) = self.models.get(path).and_then(|slot| slot.problem.as_ref()) {
            return Some(problem);
        }
        if let Some(problem) = self.pictures.get(path).and_then(|p| p.problem.as_ref()) {
            return Some(problem);
        }
        (self.seen.get(path) == Some(&None)).then_some("the file is missing")
    }

    /// Reads a model that something is about to use, if it was never read.
    pub fn expect(&mut self, path: &str) {
        if !self.models.contains_key(path) {
            let reading = self.jobs.send(Job::Read(path.to_owned())).is_ok();
            let slot = Slot {
                reading,
                ..Slot::default()
            };
            self.models.insert(path.to_owned(), slot);
        }
    }

    /// Models that are still being read.
    pub fn loading(&self) -> usize {
        self.models.values().filter(|slot| slot.reading).count()
    }

    /// The next [`Self::update`] looks for changed files, however short ago the last look was.
    pub fn look_again(&mut self) {
        self.again = true;
    }

    /// Whether files may have changed that nobody looked at yet.
    pub fn unseen(&self) -> bool {
        self.again || self.looking
    }

    /// The file of a picture that [`Self::update`] was asked for, once it was read.
    pub fn picture(&self, path: &str) -> Option<&FileBytes> {
        self.pictures.get(path)?.file.as_ref()
    }

    pub fn known(&self) -> BTreeMap<String, Arc<Model>> {
        (self.models.values())
            .filter_map(|slot| slot.ready.as_ref())
            .filter_map(|ready| Some((ready.alone.clone()?, ready.model.clone())))
            .collect()
    }

    /// Take what is finished and start what is needed for `assets` and the pictures. `true` if a
    /// model, a picture or a problem changed. The pictures are `None` if they and the assets are the
    /// same as in the last call.
    pub fn update(
        &mut self,
        assets: &BTreeMap<String, Asset>,
        pictures: Option<BTreeSet<String>>,
    ) -> bool {
        let mut changed = false;
        let mut news = pictures.is_some();
        loop {
            let done = self.done.try_recv();
            news |= done.is_ok();
            match done {
                Ok(Done::Read(path, read)) => {
                    let slot = self.models.entry(path).or_default();
                    slot.reading = false;
                    slot.stamps = read.stamps;
                    match read.result {
                        Ok(ready) => {
                            slot.ready = Some(ready);
                            slot.problem = None;
                        }
                        // Half a file may be there while another program is
                        // writing it. The last good one stays on screen.
                        Err(problem) => slot.problem = Some(problem),
                    }
                    changed = true;
                }
                Ok(Done::Bytes(path, stamp, result)) => {
                    // It may not be wanted any more.
                    if let Some(plain) = self.pictures.get_mut(&path) {
                        plain.reading = false;
                        plain.read = Some(stamp);
                        plain.problem = match result {
                            Ok(file) => {
                                plain.file = Some(file);
                                None
                            }
                            Err(problem) => Some(problem),
                        };
                        changed = true;
                    }
                }
                Ok(Done::Looked(stamps)) => {
                    self.looking = false;
                    changed |= stamps != self.seen;
                    self.seen = stamps;
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        if news {
            changed |= self.ask_for(assets, pictures);
        }
        if !self.looking && (self.again || Instant::now() >= self.next_look) {
            self.again = false;
            let parts = self.models.values().flat_map(|slot| slot.stamps.keys());
            let paths = assets.values().map(|asset| &asset.path).chain(parts);
            self.looking = self.jobs.send(Job::Look(paths.cloned().collect())).is_ok();
            self.next_look = Instant::now() + LOOK_EVERY;
        }
        changed
    }

    /// Has everything read that is new or changed. `true` if other pictures are wanted now.
    fn ask_for(
        &mut self,
        assets: &BTreeMap<String, Asset>,
        pictures: Option<BTreeSet<String>>,
    ) -> bool {
        let mut changed = false;
        for asset in assets.values().filter(|a| a.kind == AssetKind::Model) {
            let slot = self.models.entry(asset.path.clone()).or_default();
            let stale = slot.stamps.is_empty()
                || (slot.stamps.iter())
                    .any(|(path, was)| self.seen.get(path).is_some_and(|now| now != was));
            if stale && !slot.reading {
                slot.reading = self.jobs.send(Job::Read(asset.path.clone())).is_ok();
            }
        }
        if let Some(pictures) = pictures {
            self.pictures.retain(|path, _| {
                let wanted = pictures.contains(path);
                changed |= !wanted;
                wanted
            });
            for path in pictures {
                self.pictures.entry(path).or_insert_with(|| {
                    changed = true;
                    Plain::default()
                });
            }
        }
        for (path, plain) in &mut self.pictures {
            let stale = match plain.read {
                Some(was) => self.seen.get(path).is_some_and(|now| *now != was),
                None => true,
            };
            if stale && !plain.reading {
                let job = Job::Bytes(AssetKind::Texture, path.clone());
                plain.reading = self.jobs.send(job).is_ok();
            }
        }
        changed
    }

    /// The table entry of a file as it is now. Reads the file only if it may
    /// have changed since the last time.
    pub fn entry(&mut self, kind: AssetKind, path: &str) -> Result<Asset, String> {
        let full = resolve_under_root(&self.root, "level", path).map_err(|e| e.to_string())?;
        let now = Stamp::of(&full);
        if let Some((then, asset)) = self.checked.get(path)
            && Some(*then) == now
            && asset.kind == kind
        {
            return Ok(asset.clone());
        }
        let asset = Asset::from_file(&self.root, kind, path).map_err(|e| e.to_string())?;
        if let Some(stamp) = now
            && Stamp::of(&full) == now
        {
            (self.checked).insert(path.to_owned(), (stamp, asset.clone()));
        }
        Ok(asset)
    }
}

/// Files by their paths. Many models can have the same picture, and all of them get the same one.
type Held = Mutex<BTreeMap<String, FileBytes>>;

fn run(root: &Path, held: &Held, job: Job) -> Done {
    match job {
        Job::Read(path) => {
            let read = read(root, held, &path);
            Done::Read(path, read)
        }
        Job::Bytes(kind, path) => {
            let (stamp, file) = open(root, held, &path, kind);
            Done::Bytes(path, stamp, file)
        }
        Job::Look(paths) => {
            let look = |path: String| {
                let full = resolve_under_root(root, "level", &path).ok();
                (path, full.and_then(|full| Stamp::of(&full)))
            };
            Done::Looked(paths.into_iter().map(look).collect())
        }
    }
}

/// A file of the project, and which version of it that is.
fn open(
    root: &Path,
    held: &Held,
    path: &str,
    kind: AssetKind,
) -> (Option<Stamp>, Result<FileBytes, String>) {
    let full = match resolve_under_root(root, "level", path) {
        Ok(full) => full,
        Err(error) => return (None, Err(error.to_string())),
    };
    let stamp = Stamp::of(&full);
    let result = match stamp {
        None => Err(format!("`{path}` is missing")),
        Some(Stamp { bytes, .. }) if bytes > kind.max_bytes() => {
            Err(format!("`{path}` has {bytes} bytes, which is too much"))
        }
        Some(_) => {
            let all = || held.lock().unwrap_or_else(PoisonError::into_inner);
            let known = all().get(path).cloned();
            match known.filter(FileBytes::is_current) {
                Some(file) => Ok(file),
                None => (FileBytes::open(&full, kind.max_bytes()))
                    .map_err(|e| format!("`{path}`: {e}"))
                    .map(|(file, _)| {
                        all().insert(path.to_owned(), file.clone());
                        file
                    }),
            }
        }
    };
    (stamp, result)
}

fn read(root: &Path, held: &Held, path: &str) -> Read {
    let stamps = std::cell::RefCell::new(Stamps::new());
    let open = |path: &str, kind: AssetKind| {
        let (stamp, result) = open(root, held, path, kind);
        stamps.borrow_mut().insert(path.to_owned(), stamp);
        result
    };
    let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
    // A broken file may surprise the code that reads it. That must not take
    // the editor with it.
    let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let file = open(path, AssetKind::Model)?;
        let data = file.read().map_err(|e| format!("`{path}`: {e}"))?;
        let sha256 = sha256_hex(&data);
        let model = Model::held(&file, |uri| {
            let part = resolve_uri(folder, uri)
                .ok_or_else(|| format!("it points outside the project: `{uri}`"))?;
            open(&part, AssetKind::Data)
        })?;
        let solid = model.solid.triangles();
        let joints = model.rig.iter().flat_map(|rig| {
            let places = rig.at_rest();
            let names = rig.joint_names().map(str::to_owned).enumerate();
            names.map(move |(at, name)| (name, places.get(at)))
        });
        let joints: Joints = joints.collect();
        let limbs = model.doll.as_ref();
        let limbs = limbs.map_or_else(|_| Vec::new(), |doll| doll.at_rest());
        Ok(Ready {
            shape: ModelShape::new(&solid.vertices, &solid.indices)
                .map(|shape| Arc::new(shape.with_limbs(limbs))),
            alone: (stamps.borrow().len() == 1).then_some(sha256),
            joints: Arc::new(joints),
            model: Arc::new(model),
        })
    }));
    let result = made.unwrap_or_else(|_| Err("the file cannot be read".to_owned()));
    Read {
        stamps: stamps.into_inner(),
        result,
    }
}
