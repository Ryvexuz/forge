//! Sounds of the project, read on another thread.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::SystemTime;

use asset_db::catalog::resolve_uri;
use game_audio::{AudioLimits, SoundData, load_file};
use studio_ui::Context;

/// Pieces that the picture of a sound has.
const PIECES: usize = 2048;
/// Read sounds take no more memory than this, unless all of them are needed.
const MEMORY: usize = 512 << 20;

/// A sound that has been read.
#[derive(Clone)]
pub struct Sound {
    pub data: Arc<SoundData>,
    /// Lowest and highest sample of each piece, all channels together.
    pub peaks: Arc<[[f32; 2]]>,
}

pub type Read = Result<Sound, String>;

/// Which file, and whether it is music for an engine with this sample rate.
type Wanted = (String, Option<u32>);

struct Known {
    sound: Option<Read>,
    changed: Option<SystemTime>,
    /// The frame in which someone last asked for it.
    used: u64,
}

pub struct Library {
    root: PathBuf,
    known: BTreeMap<Wanted, Known>,
    ask: Sender<(Wanted, Context)>,
    receive: Receiver<(Wanted, Read)>,
    frame: u64,
    /// Changes when a sound is there or gone.
    version: u64,
}

fn changed(file: &Path) -> Option<SystemTime> {
    file.metadata().ok()?.modified().ok()
}

fn read(root: &Path, (path, rate): &Wanted) -> Read {
    let file = root.join(path);
    // A broken file may surprise the code that reads it. That must not take
    // the editor with it.
    let made = std::panic::catch_unwind(|| load_file(&file, &AudioLimits::for_memory()));
    let made = made.map_err(|_| "the file cannot be read".to_owned())?;
    let mut data = Arc::new(made.map_err(|e| e.to_string())?);
    if let Some(rate) = rate {
        data = data.at_rate(*rate, true);
    }
    let channels = usize::from(data.channels()).max(1);
    let per_piece = data.frames().div_ceil(PIECES).max(1) * channels;
    let pieces = data.samples().chunks(per_piece).map(|piece| {
        let low = piece.iter().copied().fold(f32::INFINITY, f32::min);
        let high = piece.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        [low, high]
    });
    Ok(Sound {
        peaks: pieces.collect(),
        data,
    })
}

impl Library {
    pub fn new(root: &Path) -> Self {
        let (ask, asked) = channel::<(Wanted, Context)>();
        let (send, receive) = channel();
        let folder = root.to_path_buf();
        std::thread::spawn(move || {
            for (wanted, ctx) in asked {
                let sound = read(&folder, &wanted);
                if send.send((wanted, sound)).is_err() {
                    // The bank was closed.
                    return;
                }
                ctx.request_repaint();
            }
        });
        Self {
            root: root.to_path_buf(),
            known: BTreeMap::new(),
            ask,
            receive,
            frame: 0,
            version: 0,
        }
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    /// Takes what has been read. Call this in every frame.
    pub fn update(&mut self) {
        self.frame += 1;
        for (wanted, sound) in self.receive.try_iter() {
            if let Some(known) = self.known.get_mut(&wanted) {
                known.sound = Some(sound);
                self.version += 1;
            }
        }
        let size = |known: &Known| match &known.sound {
            Some(Ok(sound)) => size_of_val(sound.data.samples()),
            _ => 0,
        };
        let mut all: usize = self.known.values().map(size).sum();
        while all > MEMORY {
            let old = self.known.iter().filter(|(_, known)| {
                // What was asked for a moment ago is still needed.
                size(known) > 0 && known.used + 2 < self.frame
            });
            let Some(oldest) = old.min_by_key(|(_, known)| known.used) else {
                break;
            };
            let oldest = oldest.0.clone();
            if let Some(gone) = self.known.remove(&oldest) {
                all -= size(&gone);
            }
        }
    }

    /// Read files again that changed.
    pub fn refresh(&mut self) {
        let (root, before) = (&self.root, self.known.len());
        self.known
            .retain(|(path, _), known| changed(&root.join(path)) == known.changed);
        if self.known.len() != before {
            self.version += 1;
        }
    }

    /// `None` as long as it is being read.
    pub fn get(&mut self, ctx: &Context, path: &str) -> Option<Read> {
        self.find(ctx, (path.to_owned(), None))
    }

    /// The sound as music for an engine with this sample rate.
    pub fn music(&mut self, ctx: &Context, path: &str, rate: u32) -> Option<Read> {
        self.find(ctx, (path.to_owned(), Some(rate)))
    }

    /// Seconds that a sound lasts, if it was read.
    pub fn length(&self, path: &str) -> Option<f64> {
        let known = self.known.get(&(path.to_owned(), None))?;
        let sound = known.sound.as_ref()?.as_ref().ok()?;
        Some(sound.data.duration_secs())
    }

    fn find(&mut self, ctx: &Context, wanted: Wanted) -> Option<Read> {
        if let Some(known) = self.known.get_mut(&wanted) {
            known.used = self.frame;
            return known.sound.clone();
        }
        let known = Known {
            sound: None,
            changed: changed(&self.root.join(&wanted.0)),
            used: self.frame,
        };
        self.known.insert(wanted.clone(), known);
        // The thread listens as long as the library is there.
        let _ = self.ask.send((wanted, ctx.clone()));
        None
    }
}

/// The sounds that can be chosen.
#[derive(Clone, Copy)]
pub struct Sounds<'a> {
    /// Paths of the sound files of the project.
    pub files: &'a [String],
    /// Paths by the names that the open level has for them.
    pub names: &'a BTreeMap<String, String>,
}

impl Sounds<'_> {
    /// The file that a bank in `folder` means, as a path in the project.
    pub fn place(&self, folder: &str, written: &str) -> String {
        if let Some(path) = self.names.get(written) {
            return path.clone();
        }
        let there = |path: &str| self.files.iter().any(|file| file == path);
        if !there(written)
            && let Some(path) = resolve_uri(folder, written)
            && there(&path)
        {
            return path;
        }
        written.to_owned()
    }
}
