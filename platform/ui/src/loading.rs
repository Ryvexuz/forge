//! Files of a project that an editor needs, read on other threads.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::SystemTime;

use crate::Context;

/// What became of a file.
pub type Loaded<T> = Result<Arc<T>, String>;
/// Reads a file, given the project folder and the path from there.
pub type Reader<T> = fn(&Path, &str) -> Result<T, String>;

struct Known<T> {
    content: Option<Loaded<T>>,
    changed: Option<SystemTime>,
}

/// Files of one kind, by their paths in the project.
pub struct Library<T> {
    root: PathBuf,
    read: Reader<T>,
    known: HashMap<String, Known<T>>,
    send: Sender<(String, Loaded<T>)>,
    receive: Receiver<(String, Loaded<T>)>,
    version: u64,
}

fn changed(file: &Path) -> Option<SystemTime> {
    file.metadata().ok()?.modified().ok()
}

impl<T: Send + Sync + 'static> Library<T> {
    pub fn new(root: &Path, read: Reader<T>) -> Self {
        let (send, receive) = channel();
        Self {
            root: root.to_path_buf(),
            read,
            known: HashMap::new(),
            send,
            receive,
            version: 0,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Changes when a file is there or gone.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Take in what has been read. Call this in every frame.
    pub fn update(&mut self) {
        for (path, content) in self.receive.try_iter() {
            if let Some(known) = self.known.get_mut(&path) {
                known.content = Some(content);
                self.version += 1;
            }
        }
    }

    /// Read files again that changed.
    pub fn refresh(&mut self) {
        let (root, before) = (&self.root, self.known.len());
        self.known
            .retain(|path, known| changed(&root.join(path)) == known.changed);
        if self.known.len() != before {
            self.version += 1;
        }
    }

    /// `None` as long as it is being read.
    pub fn get(&mut self, ctx: &Context, path: &str) -> Option<Loaded<T>> {
        if let Some(known) = self.known.get(path) {
            return known.content.clone();
        }
        let known = Known {
            content: None,
            changed: changed(&self.root.join(path)),
        };
        self.known.insert(path.to_owned(), known);
        let (root, path, read) = (self.root.clone(), path.to_owned(), self.read);
        let (send, ctx) = (self.send.clone(), ctx.clone());
        let thread = threads::spawn_beside("loading", move || {
            // A broken file may surprise the code that reads it. That must not
            // take the editor with it.
            let made = std::panic::catch_unwind(|| read(&root, &path));
            let made = made.unwrap_or_else(|_| Err("the file cannot be read".to_owned()));
            // Nobody listens any more if the editor was closed.
            let _ = send.send((path, made.map(Arc::new)));
            ctx.request_repaint();
        });
        thread.expect("a thread for loading");
        None
    }
}
