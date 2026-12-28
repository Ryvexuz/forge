//! Reads and writes the heights of the ground beside the editor, which would stand still otherwise.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use game_editor::heights::{Imported, Range};
use studio_ui::controls::dialog::{Answer, Dialog};
use studio_ui::controls::toast::ToastKind;
use studio_ui::{Context, Ui};

use crate::{LevelScreen, file_name, ui_text};

/// How often somebody looks whether it is done.
const LOOKS: Duration = Duration::from_millis(50);

/// What is on its way.
pub(crate) enum Work {
    Reading(String, Receiver<Result<Imported, String>>),
    Writing(Receiver<Result<String, String>>),
}

pub(crate) fn beside<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Receiver<T> {
    let (send, receive) = channel();
    // Without a thread nobody holds the sender, and `done` says that it could not be done.
    let _ = threads::spawn_beside("files", move || {
        // Nobody may be waiting any more.
        let _ = send.send(work());
    });
    receive
}

/// `None` while it goes on.
pub(crate) fn done<T>(from: &Receiver<Result<T, String>>) -> Option<Result<T, String>> {
    match from.try_recv() {
        Ok(done) => Some(done),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(Err("it could not be done".to_owned())),
    }
}

impl LevelScreen {
    /// Give the ground the heights of a picture, with the numbers for black and white that are in the
    /// Ground panel. This is the answer to [`crate::Request::HeightsFrom`].
    pub fn heights_from(&mut self, picture: &Path) {
        if self.heights.is_some() {
            return;
        }
        let import = self.session.heights_from(picture, self.ground.range());
        let from = beside(move || import.run());
        self.heights = Some(Work::Reading(file_name(picture), from));
    }

    /// Write the heights of the ground to a picture, a `.png` if it has no other ending. This is the
    /// answer to [`crate::Request::HeightsTo`].
    pub fn heights_to(&mut self, picture: PathBuf) {
        let mut picture = picture;
        if picture.extension().is_none() {
            picture.set_extension("png");
        }
        let range: Range = self.ground.range();
        if self.heights.is_some() {
            return;
        }
        match self.session.heights_to(&picture, range) {
            Ok(export) => self.heights = Some(Work::Writing(beside(move || export.run()))),
            Err(error) => self.toasts.push(ToastKind::Error, error.to_string()),
        }
    }

    /// Takes what is done. While heights are read, nothing else can change the level.
    pub(crate) fn follow_heights(&mut self, ctx: &Context) {
        let Some(work) = self.heights.take() else {
            return;
        };
        let done = match &work {
            Work::Reading(_, from) => match done(from) {
                None => None,
                Some(Err(error)) => Some(Err(error)),
                Some(Ok(new)) => {
                    let note = new.note.clone();
                    let taken = self.session.take_heights(new);
                    Some(taken.map(|()| note).map_err(|e| e.to_string()))
                }
            },
            Work::Writing(from) => done(from),
        };
        match done {
            Some(Ok(note)) => return self.toasts.push(ToastKind::Success, note),
            Some(Err(error)) => return self.toasts.push(ToastKind::Error, error),
            None => {}
        }
        ctx.request_repaint_after(LOOKS);
        if let Work::Reading(name, _) = &work {
            let title = format!("Reading {name}");
            let text = |ui: &mut Ui| ui_text(ui, "Large ground takes a moment.");
            let answer: Option<Answer> = Dialog::new(&title, &["Cancel"]).show(ctx, text);
            if answer.is_some() {
                return;
            }
        }
        self.heights = Some(work);
    }
}
