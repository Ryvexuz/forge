//! Roads and what stands along paths, made away from the window's thread. While somebody pulls at
//! a path, the last ones that are ready show.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};

use game_runtime::world::{Model, PathPreview, PathScene, ShownPaths};

use crate::level_edit::ModelShape;

type Shapes = BTreeMap<String, Arc<ModelShape>>;

struct Worker {
    jobs: Sender<PathScene>,
    done: Receiver<(ShownPaths, Shapes)>,
}

/// Keeps what the paths of a level put into it up to date.
#[derive(Default)]
pub(super) struct Laid {
    /// Started with the first path.
    worker: Option<Worker>,
    /// The step of the level that is known, see [`LevelEditor::moment`](crate::level_edit::LevelEditor::moment).
    pub moment: Option<u64>,
    /// The pictures of its roads.
    pub pictures: Vec<String>,
    wanted: PathScene,
    asked: PathScene,
    busy: bool,
    pub shown: Arc<ShownPaths>,
    pub shapes: Shapes,
}

impl Laid {
    /// Call this once for each frame, with the paths if anything about them may have changed. It
    /// never waits. `true` if what shows changed.
    pub fn update(&mut self, scene: Option<PathScene>) -> bool {
        self.wanted = scene.unwrap_or_else(|| std::mem::take(&mut self.wanted));
        let mut changed = false;
        if let Some(worker) = &self.worker {
            match worker.done.try_recv() {
                Ok((shown, shapes)) => {
                    self.shown = Arc::new(shown);
                    self.shapes = shapes;
                    self.busy = false;
                    changed = true;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.worker = None;
                    self.busy = false;
                    self.shown = Arc::new(ShownPaths {
                        problems: vec!["what is along the paths could not be made".to_owned()],
                        ..ShownPaths::default()
                    });
                    self.shapes.clear();
                    changed = true;
                }
            }
        }
        // Changes that come while it works are taken together afterwards.
        if self.busy || self.asked == self.wanted {
            return changed;
        }
        self.asked = self.wanted.clone();
        let worker = self.worker.get_or_insert_with(start);
        self.busy = worker.jobs.send(self.asked.clone()).is_ok();
        changed
    }

    /// Whether something newer than what shows is being made.
    pub fn pending(&self) -> bool {
        self.busy
    }
}

fn start() -> Worker {
    let (jobs, todo) = channel::<PathScene>();
    let (send, done) = channel();
    // It ends once the sender of jobs is gone.
    let work = move || {
        let mut preview = PathPreview::default();
        let mut known: BTreeMap<String, (Arc<Model>, Option<Arc<ModelShape>>)> = BTreeMap::new();
        while let Ok(scene) = todo.recv() {
            let shown = preview.update(&scene);
            let mut old = std::mem::take(&mut known);
            for (name, model) in &shown.models {
                let shape = match old.remove(name) {
                    Some((of, shape)) if Arc::ptr_eq(&of, model) => shape,
                    _ => {
                        let solid = model.solid.triangles();
                        ModelShape::new(&solid.vertices, &solid.indices).map(Arc::new)
                    }
                };
                known.insert(name.clone(), (model.clone(), shape));
            }
            let shapes = known.iter();
            let shapes =
                shapes.filter_map(|(name, (_, shape))| Some((name.clone(), shape.clone()?)));
            if send.send((shown, shapes.collect())).is_err() {
                break;
            }
        }
    };
    threads::spawn_beside("laid paths", work).expect("a thread for what lies along paths");
    Worker { jobs, done }
}
