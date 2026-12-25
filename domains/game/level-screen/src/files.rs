//! The files of the project, and what follows for the level and the graphs when they are moved.

use asset_db::catalog::resolve_uri;
use project_screen::{Notice, OpenFile, Pick};
use studio_ui::Context;
use studio_ui::controls::toast::ToastKind;

use crate::{LevelScreen, Next, Request, graphs};

/// When [`LevelScreen::say_what_is_open`] was last right.
#[derive(Default, PartialEq)]
pub struct Told {
    revision: u64,
    unsaved: bool,
    graphs: Vec<(String, bool)>,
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
                    toasts.push_with_action(kind, text, "Undo", "files_undo");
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
            Pick::Graph(path) => self.open_graph(&path),
            Pick::Place(path) => {
                let at = self.viewport.camera.pivot;
                let done = self.session.place(&path, at).map(|_| ());
                self.report(done);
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
            graphs: (self.graphs.all())
                .map(|graph| (graph.path().to_owned(), graph.is_dirty()))
                .collect(),
        };
        // The graphs do not say when they change.
        if now == self.told_files && !now.graphs.iter().any(|(_, unsaved)| *unsaved) {
            return;
        }
        let level = self.level_path().map(|path| OpenFile {
            path,
            unsaved: now.unsaved,
            uses: (editor.level().assets.values())
                .map(|asset| asset.path.clone())
                .collect(),
        });
        let graphs = self.graphs.all().map(|graph| {
            let path = graph.path();
            let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
            let files = graph
                .graph()
                .clips
                .iter()
                .filter_map(|clip| clip.file.as_ref());
            OpenFile {
                path: path.to_owned(),
                unsaved: graph.is_dirty(),
                uses: files.filter_map(|file| resolve_uri(folder, file)).collect(),
            }
        });
        let open = level.into_iter().chain(graphs).collect();
        self.files.open = open;
        self.told_files = now;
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
        let changed = |path: &str| moved.changed.iter().any(|changed| changed == path);
        let open: Vec<String> = (self.graphs.all())
            .map(|graph| graph.path().to_owned())
            .collect();
        for path in open {
            if let Some(new) = new_path(&path) {
                self.dock.close(&graphs::panel_of(&path));
                self.graphs.close(&path);
                self.open_graph(new);
            } else if changed(&path) {
                self.graphs.close(&path);
                if let Err(error) = self.graphs.open(&self.session, &path) {
                    self.dock.close(&graphs::panel_of(&path));
                    self.toasts.push(ToastKind::Error, error);
                }
            }
        }
        let Some(level) = self.level_path() else {
            return;
        };
        if let Some(new) = new_path(&level).filter(|new| *new != level) {
            self.open_level(new);
        } else if changed(&level) {
            self.go(Next::Reload);
        }
    }
}
