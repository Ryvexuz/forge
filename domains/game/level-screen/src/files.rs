//! The files of the project, and what follows for the level and the other open files when they are moved.

use asset_db::catalog::resolve_uri;
use game_editor::commands::Step;
use live_link::level_document::AssetKind;
use project_screen::{Notice, OpenFile, Pick};
use sound_screen::Sounds;
use studio_ui::Context;
use studio_ui::controls::toast::ToastKind;
use words_screen::FOLDER;

use crate::beside::Editor;
use crate::commands::FILES_UNDO;
use crate::texts::opened_as;
use crate::{LevelScreen, Next, Request, beside};

/// When [`LevelScreen::say_what_is_open`] was last right.
#[derive(Default, PartialEq)]
pub struct Told {
    revision: u64,
    unsaved: bool,
    beside: Vec<(String, bool)>,
}

impl LevelScreen {
    /// Take over what other threads found out about the files. Call this once per frame.
    pub(crate) fn watch_files(&mut self, ctx: &Context) {
        self.say_what_is_open();
        self.files.update(ctx);
        for notice in self.files.take_notices() {
            match notice {
                Notice::Done(text) => {
                    let kind = ToastKind::Success;
                    let toasts = &mut self.toasts;
                    toasts.push_with_action(kind, text, "Undo", FILES_UNDO);
                }
                Notice::Told(text) => self.toasts.push(ToastKind::Success, text),
                Notice::Failed(text) => self.toasts.push(ToastKind::Error, text),
            }
        }
        self.follow_files();
    }

    /// What a double click in the files asks for.
    pub(crate) fn pick(&mut self, pick: Pick, ctx: &Context) {
        match pick {
            Pick::Level(path) => self.open_level(&path),
            Pick::Edit(path) => self.open_file(&path),
            Pick::BringIn => self.request = Some(Request::Files),
            Pick::Place(path) => {
                let inputs = [("path", path.as_str().into())];
                let done = self.act("object.from_file", inputs, Step::default());
                self.report(done.map(drop));
                // Undo is meant for the level now, and not for the files.
                if let Some(view) = self.view.id {
                    ctx.memory_mut(|memory| memory.request_focus(view));
                }
            }
        }
    }

    fn open_level(&mut self, path: &str) {
        let path = self.session.root().join(path);
        self.next(Next::Leave(Request::Open(path)));
    }

    /// The level by its path in the project.
    fn level_path(&self) -> Option<String> {
        let path = self.session.path().strip_prefix(self.session.root()).ok()?;
        Some(path.to_str()?.replace(std::path::MAIN_SEPARATOR, "/"))
    }

    /// Files with unsaved changes, and those they need, have to stay where they are.
    fn say_what_is_open(&mut self) {
        let editor = &self.session.editor;
        let now = Told {
            revision: editor.revision(),
            unsaved: editor.is_dirty(),
            beside: (self.beside.all())
                .map(|(path, editor)| (path.to_owned(), editor.is_dirty()))
                .collect(),
        };
        // The editors do not say when they change.
        if now == self.told_files && !now.beside.iter().any(|(_, unsaved)| *unsaved) {
            return;
        }
        self.files.open = self.open_files();
        self.told_files = now;
    }

    /// The level and the files that have a panel of their own.
    pub(crate) fn open_files(&self) -> Vec<OpenFile> {
        let editor = &self.session.editor;
        let level = self.level_path().map(|path| OpenFile {
            path,
            unsaved: editor.is_dirty(),
            uses: (editor.level().assets.values())
                .map(|asset| asset.path.clone())
                .collect(),
        });
        let beside = self.beside.all().map(|(path, editor)| OpenFile {
            path: path.to_owned(),
            unsaved: editor.is_dirty(),
            uses: self.used_by(path, editor),
        });
        level.into_iter().chain(beside).collect()
    }

    /// The files that an open file names now, by their paths in the project.
    fn used_by(&self, path: &str, editor: &Editor) -> Vec<String> {
        let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
        match editor {
            Editor::Graph(graph) => (graph.graph().clips.iter())
                .filter_map(|clip| resolve_uri(folder, clip.file.as_ref()?))
                .collect(),
            Editor::Bank(bank) => {
                let files = self.files.by_kind().get(&AssetKind::Sound);
                let sounds = Sounds {
                    files: files.map_or(&[], Vec::as_slice),
                    names: &beside::sound_names(&self.session),
                };
                let written = bank.bank().sounds();
                (written.iter())
                    .map(|written| sounds.place(folder, written))
                    .collect()
            }
            Editor::Effect(effect) => (effect.effect().pictures().into_iter())
                .filter_map(|picture| resolve_uri(folder, picture))
                .collect(),
            Editor::Words(words) => {
                let tables = words.book().tables();
                let files = |table: &words::Table| {
                    let own = format!("{path}/{}.{}", table.language, words::ENDING);
                    std::iter::once(own)
                        .chain(table.fonts.clone())
                        .collect::<Vec<_>>()
                };
                tables.flat_map(files).collect()
            }
            Editor::Script(script) => game_script::requires(path, script.text()),
            Editor::Decal(decal) => (decal.decal().pictures())
                .filter_map(|picture| resolve_uri(folder, picture))
                .collect(),
            Editor::Material(material) => (material.material().files().into_iter())
                .filter_map(|(_, file)| resolve_uri(folder, &file))
                .collect(),
            Editor::Mind(mind) => (mind.mind().files().into_iter())
                .filter_map(|file| resolve_uri(folder, file))
                .collect(),
            Editor::Menu(menu) => (menu.screen().files().into_iter())
                .filter_map(|(_, file)| resolve_uri(folder, &file))
                .collect(),
            // Neither of them names a file.
            Editor::Input(_) | Editor::Network(_) => Vec::new(),
            Editor::Sequence(sequence) => (sequence.def().files().into_iter())
                .filter_map(|(_, file)| resolve_uri(folder, &file))
                .collect(),
        }
    }

    /// Read what is open here again, if files were moved. None of it has unsaved changes then.
    fn follow_files(&mut self) {
        let Some(moved) = self.files.take_moved() else {
            return;
        };
        let new_path = |path: &str| {
            let mut moved = moved.moved.iter();
            moved
                .find(|(from, _)| from == path)
                .map(|(_, to)| to.as_str())
        };
        let changed = |path: &str| {
            let mut touched =
                (moved.changed.iter()).chain(moved.moved.iter().map(|(from, _)| from));
            moved.changed.iter().any(|changed| changed == path)
                || path == FOLDER && touched.any(|file| opened_as(file) == FOLDER)
        };
        let open: Vec<String> = (self.beside.all())
            .map(|(path, _)| path.to_owned())
            .collect();
        for path in open {
            if let Some(new) = new_path(&path) {
                self.dock.close(&beside::panel_of(&path));
                self.beside.close(&path);
                self.open_file(new);
            } else if changed(&path) {
                self.beside.close(&path);
                if let Err(error) = self.beside.open(&self.session, &path) {
                    self.dock.close(&beside::panel_of(&path));
                    self.toasts.push(ToastKind::Error, error);
                }
            }
        }
        let Some(level) = self.level_path() else {
            return;
        };
        let new = new_path(&level).filter(|new| *new != level);
        let to = |path: &str| new_path(path).map(str::to_owned);
        if new.is_none() && !changed(&level) {
            self.session.editor.steps_follow(&to);
            return;
        }
        if self.session.follow(&to).is_ok_and(|done| done) {
            return;
        }
        // Without the steps to undo, because they are for another level now.
        match new {
            Some(new) => self.open_level(new),
            None => self.go(Next::Reload),
        }
    }
}
