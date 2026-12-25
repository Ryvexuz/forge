//! Asking for files with the dialogs of the system.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use studio_ui::Context;

use crate::template::Template;

/// What a dialog asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Question {
    OpenLevel,
    /// The folder that the new project becomes.
    NewProject(Template),
}

/// Opens a dialog that starts in the folder, and gives back where the answer
/// will arrive: `None` if the person changed their mind.
pub type Asker = Box<dyn FnMut(Question, Option<PathBuf>) -> Receiver<Option<PathBuf>>>;

pub struct Files {
    ask: Asker,
    open: Option<(Question, Receiver<Option<PathBuf>>)>,
}

impl Files {
    pub fn new(ask: Asker) -> Self {
        Self { ask, open: None }
    }

    /// One dialog at a time.
    pub fn ask(&mut self, ctx: &Context, question: Question, folder: Option<PathBuf>) {
        if self.open.is_none() {
            self.open = Some((question, (self.ask)(question, folder)));
            ctx.request_repaint();
        }
    }

    pub fn waiting(&self) -> bool {
        self.open.is_some()
    }

    /// The path that was chosen, once.
    pub fn answer(&mut self) -> Option<(Question, PathBuf)> {
        let (_, receiver) = self.open.as_ref()?;
        let path = match receiver.try_recv() {
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => None,
            Ok(path) => path,
        };
        let (question, _) = self.open.take()?;
        Some((question, path?))
    }
}

/// The dialogs of the desktop. They run on their own thread, so Studio goes on
/// drawing while one is open.
pub fn system_dialogs() -> Asker {
    Box::new(|question, folder| {
        let (send, receive) = channel();
        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new();
            if let Some(folder) = folder {
                dialog = dialog.set_directory(folder);
            }
            let path = match question {
                Question::OpenLevel => dialog
                    .set_title("Open Level")
                    .add_filter("Levels", &["bslevel"])
                    .pick_file(),
                Question::NewProject(template) => dialog
                    .set_title("New Project")
                    .set_file_name(template.name())
                    .save_file(),
            };
            // Studio may be closed by now.
            let _ = send.send(path);
        });
        receive
    })
}

/// The level that `path` means: itself, or the first one of a project folder.
pub fn level_in(path: &Path) -> Result<PathBuf, String> {
    if !path.is_dir() {
        return Ok(path.to_owned());
    }
    let shown = |error: std::io::Error| format!("{}: {error}", path.display());
    let mut levels = Vec::new();
    for folder in [path.join("levels"), path.to_owned()] {
        if !folder.is_dir() {
            continue;
        }
        for entry in folder.read_dir().map_err(shown)? {
            let file = entry.map_err(shown)?.path();
            if file.extension().is_some_and(|ending| ending == "bslevel") {
                levels.push(file);
            }
        }
        if !levels.is_empty() {
            break;
        }
    }
    levels.sort();
    let first = levels.into_iter().next();
    first.ok_or_else(|| format!("There is no level in {}", path.display()))
}
