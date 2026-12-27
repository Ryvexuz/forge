//! The walkable surfaces of the level that is open, built away from the window's thread and
//! brought up to date after changes, so that editing never waits for them.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};

use foundation::vec::Vec3;
use game_runtime::world::{Mesh, NavDrawing, NavPreview};
use live_link::level_document::LevelDocument;
use threads::Pool;

use super::Session;

/// What shows of one walker size.
#[derive(Debug, Default)]
pub struct NavShown {
    pub drawing: NavDrawing,
    /// The border of the surfaces.
    pub edges: Vec<[Vec3; 2]>,
    /// The number and name of each area type of the level.
    pub areas: Vec<(u8, String)>,
    /// The name of the walker size, if it has one.
    pub size: Option<String>,
    /// Whether the level has walkers' sizes to build for.
    pub walkable: bool,
    /// Why there are no surfaces, or not all of them.
    pub problem: Option<String>,
}

/// What the surfaces were asked for last.
#[derive(PartialEq)]
struct Asked {
    revision: u64,
    /// The models that are read, to notice when one arrives.
    models: Vec<usize>,
    size: usize,
    /// Where large ground is looked at.
    near: Option<[i32; 2]>,
}

/// The surfaces of large ground follow what is looked at in steps of this many metres.
const FOLLOWS: f32 = 16.0;

struct Job {
    level: LevelDocument,
    models: BTreeMap<String, Arc<Mesh>>,
    size: usize,
    near: Vec3,
}

struct Worker {
    jobs: Sender<Job>,
    done: Receiver<NavShown>,
}

/// Keeps the surfaces of a session up to date.
#[derive(Default)]
pub struct SurfaceView {
    /// Started with the first thing to build.
    worker: Option<Worker>,
    asked: Option<Asked>,
    busy: bool,
    shown: Option<NavShown>,
}

impl SurfaceView {
    /// Call this once for each frame in which the surfaces show, with the walker size to show and
    /// the place that is looked at: large ground only shows around it. It never waits. `true` if what shows changed.
    pub fn update(&mut self, session: &Session, size: usize, near: Vec3) -> bool {
        let mut changed = false;
        if let Some(worker) = &self.worker {
            match worker.done.try_recv() {
                Ok(shown) => {
                    self.shown = Some(shown);
                    self.busy = false;
                    changed = true;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.worker = None;
                    self.busy = false;
                    self.shown = Some(NavShown {
                        problem: Some("the surfaces could not be built".to_owned()),
                        ..NavShown::default()
                    });
                    return true;
                }
            }
        }
        // Changes that come while it builds are taken together afterwards.
        if self.busy {
            return changed;
        }
        let terrain = session.editor.level().terrain.as_ref();
        let near = terrain
            .filter(|terrain| terrain.land.is_some() && near.is_finite())
            .map(|_| [near.x, near.z].map(|v| (v / FOLLOWS).round() as i32));
        let asked = Asked {
            revision: session.editor.revision(),
            models: (session.models())
                .map(|(_, model)| Arc::as_ptr(model) as usize)
                .collect(),
            size,
            near,
        };
        if self.asked.as_ref() == Some(&asked) {
            return changed;
        }
        self.asked = Some(asked);
        let [x, z] = near.unwrap_or_default().map(|n| n as f32 * FOLLOWS);
        let mut level = session.editor.level().clone();
        level.terrain = session
            .editor
            .shown_ground()
            .map(|ground| (*ground).clone());
        let job = Job {
            level,
            models: (session.models())
                .map(|(name, model)| (name.to_owned(), model.solid.clone()))
                .collect(),
            size,
            near: Vec3::new(x, 0.0, z),
        };
        let worker = self.worker.get_or_insert_with(start);
        self.busy = worker.jobs.send(job).is_ok();
        changed
    }

    /// Whether what shows is older than the level.
    pub fn pending(&self) -> bool {
        self.busy
    }

    pub fn shown(&self) -> Option<&NavShown> {
        self.shown.as_ref()
    }

    /// Forget everything, for another level.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

fn start() -> Worker {
    let (jobs, todo) = channel::<Job>();
    let (send, done) = channel();
    // It ends once the sender of jobs is gone.
    let thread = threads::spawn_beside("navigation preview", move || {
        let mut preview = NavPreview::new(Pool::shared());
        while let Ok(job) = todo.recv() {
            if send.send(build(&mut preview, &job)).is_err() {
                break;
            }
        }
    });
    thread.expect("a thread for navigation");
    Worker { jobs, done }
}

fn build(preview: &mut NavPreview, job: &Job) -> NavShown {
    let done = preview.update(&job.level, job.near, |asset| job.models.get(asset).cloned());
    let drawing = preview.drawing(job.size).unwrap_or_default();
    NavShown {
        edges: border(&drawing),
        drawing,
        areas: (preview.areas().iter())
            .map(|(name, &area)| (area, name.clone()))
            .collect(),
        size: preview
            .sizes()
            .get(job.size)
            .and_then(|size| size.name.clone()),
        walkable: !preview.sizes().is_empty(),
        problem: done.err(),
    }
}

/// The edges that only one triangle has.
fn border(drawing: &NavDrawing) -> Vec<[Vec3; 2]> {
    // To the millimetre, so that the same corner of two polygons is one.
    let key = |at: Vec3| at.to_array().map(|c| (c * 1000.0).round() as i64);
    let mut edges = BTreeMap::new();
    for (corners, _) in &drawing.triangles {
        for i in 0..3 {
            let (a, b) = (corners[i], corners[(i + 1) % 3]);
            let ends = (key(a).min(key(b)), key(a).max(key(b)));
            edges.entry(ends).or_insert((0, [a, b])).0 += 1;
        }
    }
    edges
        .into_values()
        .filter(|&(count, _)| count == 1)
        .map(|(_, edge)| edge)
        .collect()
}
