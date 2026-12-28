//! The files of a project as a screen of Studio: a tree of folders, a grid of pictures or a list,
//! a search with filters, and what each file is, needs and is needed by.
//!
//! [`ProjectScreen`] shows them in any part of a window. Files and folders are renamed, moved and
//! deleted here together with everything that refers to them, and each of these can be undone.
//! Slow work never holds up the window: `librarian.rs` keeps the catalogue on a thread of its
//! own, and `previews.rs` makes the pictures of what shows on a few more.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpu::GpuContext;
use studio_ui::controls::grid::GridState;
use studio_ui::controls::scroll::RowScroll;
use studio_ui::controls::table::{RowSet, TableState};
use studio_ui::controls::tree::TreeState;
use studio_ui::{CommandSet, Context, Id};

pub mod at_once;
mod commands;
mod details;
mod dialogs;
mod folders;
mod foreign;
mod formats;
mod kinds;
mod librarian;
mod menus;
mod models;
mod pictures;
mod previews;
mod saved;
mod scenes;
mod screen;
mod shelf;
mod shrink;
mod sounds;
mod sources;

pub use formats::formats;
pub use kinds::FileKind;
pub use librarian::{By, Files, Show, Wanted};

use details::About;
use dialogs::Question;
use folders::{key, new_place};
use librarian::{Librarian, Listed, News, Order, Project, Task};
use previews::Previews;

fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

fn name_of(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

fn joined(folder: &str, name: &str) -> String {
    match folder {
        "" => name.to_owned(),
        folder => format!("{folder}/{name}"),
    }
}

/// What someone wants done with a file. The paths are those in the project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pick {
    /// Put it into the level, at whatever place fits.
    Place(String),
    /// A level to open.
    Level(String),
    /// A file with an editor of its own to open: an animation graph, a sound bank, a
    /// particle effect or a menu.
    Edit(String),
    /// Files from elsewhere. Ask for them with a dialog of the system and give them to
    /// [`ProjectScreen::bring_in`].
    BringIn,
}

/// Files that have changed because something was moved. Whoever has them open should read them
/// again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Moved {
    /// Files with another path, old path first.
    pub moved: Vec<(String, String)>,
    /// Files with new content, because they refer to a moved one, by their new path.
    pub changed: Vec<String>,
}

/// Something to tell the person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// It worked, and [`ProjectScreen::undo`] takes it back.
    Done(String),
    /// It worked, and there is nothing to take back.
    Told(String),
    Failed(String),
}

/// A file that is open in an editor.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenFile {
    pub path: String,
    /// It has changes that are not in the file yet.
    pub unsaved: bool,
    /// What it needs, saved or not.
    pub uses: Vec<String>,
}

/// Which part of the screen the person works in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Part {
    #[default]
    Files,
    Folders,
}

/// Something in the list below the folders.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Kept {
    #[default]
    Nothing,
    /// All files with a label.
    Collection(String),
    Search(String),
}

pub struct ProjectScreen {
    root: PathBuf,
    librarian: Option<Librarian>,
    previews: Option<Previews>,
    card: Option<Arc<GpuContext>>,
    project: Option<Arc<Project>>,
    listed: Option<Arc<Listed>>,
    /// Before the project is read for the first time.
    none: Files,
    wanted: Wanted,
    /// What the librarian was asked for last.
    ordered: Option<Wanted>,
    /// Looks at the disk that were asked for, and that are done.
    looks: u64,
    looked: u64,
    problem: Option<String>,
    grid: GridState,
    table: TableState,
    tree: TreeState<u64>,
    /// A list instead of pictures.
    pub as_list: bool,
    /// Folders to go back to, and the place in them.
    history: Vec<String>,
    at: usize,
    /// Select these as soon as they are listed.
    show_next: Vec<String>,
    /// And type a name for this one.
    rename_next: Option<String>,
    /// A task is under way, and others have to wait.
    busy: bool,
    question: Option<Question>,
    commands: CommandSet,
    part: Part,
    about: Option<About>,
    /// Being typed.
    new_label: String,
    /// The collection or search that a menu is open for.
    kept: Kept,
    /// Files that wait for a folder to be moved or copied to.
    cut: Vec<String>,
    copying: bool,
    /// Files from elsewhere that wait to be brought in, and the folder for them.
    arriving: Vec<PathBuf>,
    arriving_in: String,
    more_arrive: bool,
    notices: Vec<Notice>,
    moved: Moved,
    /// Of the files, the list and the tree.
    ids: [Option<Id>; 3],
    /// Files that are open elsewhere. They are not moved while they have unsaved changes, and not
    /// deleted.
    pub open: Vec<OpenFile>,
    /// Files that somebody else knows to be wrong, and why. They are marked.
    pub wrong: Arc<BTreeMap<String, String>>,
}

impl Default for ProjectScreen {
    fn default() -> Self {
        Self {
            root: PathBuf::new(),
            librarian: None,
            previews: None,
            card: None,
            project: None,
            listed: None,
            none: Files::new(),
            wanted: Wanted::default(),
            ordered: None,
            looks: 0,
            looked: 0,
            problem: None,
            grid: GridState::with_size(72.0),
            table: TableState::default(),
            tree: TreeState::default(),
            as_list: false,
            history: vec![String::new()],
            at: 0,
            show_next: Vec::new(),
            rename_next: None,
            busy: false,
            question: None,
            commands: commands::all(),
            part: Part::Files,
            about: None,
            new_label: String::new(),
            kept: Kept::default(),
            cut: Vec::new(),
            copying: false,
            arriving: Vec::new(),
            arriving_in: String::new(),
            more_arrive: false,
            notices: Vec::new(),
            moved: Moved::default(),
            ids: [None; 3],
            open: Vec::new(),
            wrong: Arc::default(),
        }
    }
}

impl ProjectScreen {
    /// Look for new and changed files now. Changes are also noticed without this, a few seconds
    /// later.
    pub fn rescan(&mut self, ctx: &Context, root: &Path) {
        if self.librarian.is_none() || self.root != root {
            let card = self.card.take();
            *self = Self {
                root: root.to_path_buf(),
                librarian: Some(Librarian::new(ctx, root)),
                previews: Some(Previews::new(ctx, root)),
                as_list: self.as_list,
                open: std::mem::take(&mut self.open),
                ..Self::default()
            };
            self.tree.set_expanded(key(""), true);
            if let Some(card) = card {
                self.set_card(&card);
            }
        }
        self.looks += 1;
        self.order(Order::Look(self.looks));
    }

    /// The project folder.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The graphics card of the interface, to draw models, levels, effects and menus with.
    pub fn set_card(&mut self, card: &Arc<GpuContext>) {
        if let Some(previews) = &mut self.previews {
            previews.set_card(card);
        }
        if !(self.card.as_ref()).is_some_and(|known| Arc::ptr_eq(known, card)) {
            self.card = Some(card.clone());
        }
    }

    /// Whether files that were asked for with [`Self::rescan`] are still being looked for.
    pub fn scanning(&self) -> bool {
        self.looked < self.looks
    }

    /// Whether files are being changed at the moment.
    pub fn busy(&self) -> bool {
        self.busy || !self.arriving.is_empty()
    }

    /// Whether any picture is still being made.
    pub fn drawing(&self) -> bool {
        self.previews.as_ref().is_some_and(Previews::working)
    }

    /// Memory for pictures, in bytes.
    pub fn picture_bytes(&self) -> usize {
        self.previews.as_ref().map_or(0, Previews::bytes)
    }

    /// Everything that a level can use, by kind.
    pub fn by_kind(&self) -> &Files {
        self.project.as_ref().map_or(&self.none, |it| &it.by_kind)
    }

    /// Which files show.
    pub fn wanted(&self) -> &Wanted {
        &self.wanted
    }

    /// Whether the keyboard is in the files or the folders. Then letters, Delete and undo are
    /// meant for them.
    pub fn has_keyboard(&self, ctx: &Context) -> bool {
        let focus = ctx.memory(|memory| memory.focused());
        focus.is_some() && self.ids.contains(&focus)
    }

    /// Whether a question about files is waiting for an answer.
    pub fn is_asking(&self) -> bool {
        self.question.is_some()
    }

    pub fn take_notices(&mut self) -> Vec<Notice> {
        std::mem::take(&mut self.notices)
    }

    /// What was moved or rewritten since the last time.
    pub fn take_moved(&mut self) -> Option<Moved> {
        let moved = std::mem::take(&mut self.moved);
        (moved != Moved::default()).then_some(moved)
    }

    /// Take back the last change to the files.
    pub fn undo(&mut self) {
        self.back_step(Order::Undo);
    }

    pub fn redo(&mut self) {
        self.back_step(Order::Redo);
    }

    fn back_step(&mut self, order: Order) {
        let project = self.project.as_ref();
        let step = project.and_then(|project| match order {
            Order::Undo => project.undo.as_ref(),
            _ => project.redo.as_ref(),
        });
        let Some(step) = step.filter(|_| !self.busy) else {
            return;
        };
        let blocked = dialogs::blocked(&self.open, &step.touches, &step.deletes);
        if blocked.is_empty() {
            self.busy = true;
            self.order(order);
        } else {
            self.notices.push(Notice::Failed(blocked.join("\n")));
        }
    }

    /// Go to a file or folder and select it.
    pub fn reveal(&mut self, path: &str) {
        self.go_to(folder_of(path));
        self.stop_searching();
        self.show_next = vec![path.to_owned()];
        self.ask_for_list();
        // It may show already.
        self.show_waiting();
    }

    /// Search the project, as if it was typed.
    pub fn search_for(&mut self, text: &str) {
        text.clone_into(&mut self.wanted.text);
    }

    fn order(&self, order: Order) {
        if let Some(librarian) = &self.librarian {
            librarian.order(order);
        }
    }

    // --- News --------------------------------------------------------------

    /// Take over what the other threads have finished. Call this once per frame, whether the
    /// screen shows or not.
    pub fn update(&mut self, ctx: &Context) {
        while let Some(news) = self.librarian.as_ref().and_then(Librarian::news) {
            match news {
                News::Project(project) => {
                    if let Some(old) = self.project.replace(project) {
                        self.order(Order::Drop(Box::new(old)));
                    }
                    if let Some(previews) = &mut self.previews {
                        previews.project_changed();
                    }
                    self.about = None;
                }
                News::Listed(listed) => self.take_list(listed),
                News::Planned(plan) => {
                    self.busy = false;
                    self.planned(*plan);
                }
                News::Done(done) => {
                    self.busy = false;
                    if let Some(previews) = &mut self.previews {
                        previews.moved(&done.moved);
                    }
                    self.history_follows(&done.moved);
                    self.moved.moved.extend(done.moved);
                    self.moved.changed.extend(done.changed);
                    if !done.said.is_empty() {
                        let notice = if done.fresh {
                            Notice::Done
                        } else {
                            Notice::Told
                        };
                        self.notices.push(notice(done.said));
                    }
                    if !done.show.is_empty() {
                        self.arrived(done.show);
                    }
                    if let Some(report) = done.report {
                        self.question = Some(Question::Report(report));
                    }
                }
                News::Failed(problem) => {
                    self.busy = false;
                    self.rename_next = None;
                    self.notices.push(Notice::Failed(problem));
                }
                News::Problem(problem) => self.problem = problem,
                News::Looked(number) => self.looked = number,
            }
        }
        self.take_arrivals(ctx);
        if let Some(previews) = &mut self.previews {
            previews.update(ctx);
        }
    }

    fn take_list(&mut self, listed: Arc<Listed>) {
        let old = self.listed.take();
        if let Some(old) = &old {
            // The same files stay selected, wherever they are now.
            let new_place = |row: usize| listed.place(old.rows.get(row)?.path());
            self.grid.items_moved(new_place);
            self.table.rows_moved(new_place);
            if old.wanted != listed.wanted {
                self.grid.scroll = RowScroll::default();
                self.table.scroll = RowScroll::default();
            }
            if old.wanted.folder != listed.wanted.folder {
                self.clear_selection();
            }
        }
        self.listed = Some(listed);
        self.about = None;
        if let Some(old) = old {
            self.order(Order::Drop(Box::new(old)));
        }
        self.show_waiting();
    }

    /// Select what [`Self::show_next`] waits for, if it is there now.
    fn show_waiting(&mut self) {
        let Some(listed) = &self.listed else {
            return;
        };
        if self.show_next.is_empty() || listed.wanted != self.wanted {
            return;
        }
        let places: Vec<usize> = (self.show_next.iter())
            .filter_map(|path| listed.place(path))
            .collect();
        let Some(&first) = places.first() else {
            return;
        };
        self.show_next.clear();
        self.grid.select(first);
        self.table.select(first);
        for place in places {
            self.grid.selection.insert(place);
            self.table.selection.insert(place);
        }
        self.part = Part::Files;
        self.about = None;
    }

    /// Files are at a new place after a change. Go there, if they are not in view anyway.
    fn arrived(&mut self, paths: Vec<String>) {
        let shows = |path: &String| {
            let listed = self.listed.as_ref();
            listed.is_some_and(|listed| listed.place(path).is_some())
        };
        let from_tree = self.part == Part::Folders;
        if paths.iter().any(shows) {
            self.show_next = paths;
            self.show_waiting();
        } else if let Some(folder) = paths.first().filter(|_| from_tree) {
            // Someone who works in the tree stays there.
            if let Some(project) = &self.project
                && project.catalog.has_folder(folder)
            {
                self.tree.select(&project.folders, key(folder));
                let folder = folder.clone();
                self.go_to(&folder);
            }
        }
    }

    /// Folders that were moved are found under their new path.
    fn history_follows(&mut self, moved: &[(String, String)]) {
        let Some(project) = &self.project else {
            return;
        };
        for folder in &mut self.history {
            let new = new_place(&project.catalog, folder, moved);
            if let Some(new) = new {
                *folder = new;
            }
        }
        self.wanted.folder.clone_from(&self.history[self.at]);
    }

    // --- Where the person is -----------------------------------------------

    fn go_to(&mut self, folder: &str) {
        if self.wanted.folder == folder {
            return;
        }
        self.history.truncate(self.at + 1);
        self.history.push(folder.to_owned());
        if self.history.len() > 100 {
            self.history.remove(0);
        }
        self.at = self.history.len() - 1;
        self.wanted.folder = folder.to_owned();
        self.select_folder();
    }

    fn step_back(&mut self, by: isize) {
        let at = self.at.saturating_add_signed(by);
        let Some(folder) = self.history.get(at) else {
            return;
        };
        self.at = at;
        self.wanted.folder.clone_from(folder);
        self.select_folder();
    }

    /// The tree shows where the files are.
    fn select_folder(&mut self) {
        if let Some(project) = &self.project {
            let key = key(&self.wanted.folder);
            if project.folders.path(key).is_some() && !self.tree.is_selected(key) {
                self.tree.select(&project.folders, key);
            }
        }
    }

    fn stop_searching(&mut self) {
        self.wanted = Wanted {
            folder: std::mem::take(&mut self.wanted.folder),
            order: self.wanted.order,
            descending: self.wanted.descending,
            ..Wanted::default()
        };
    }

    fn ask_for_list(&mut self) {
        // A folder that is gone shows what is left above it.
        if let Some(project) = &self.project {
            while !project.catalog.has_folder(&self.wanted.folder) {
                self.wanted.folder = folder_of(&self.wanted.folder).to_owned();
            }
        }
        if self.ordered.as_ref() != Some(&self.wanted) {
            self.ordered = Some(self.wanted.clone());
            self.order(Order::List(self.wanted.clone()));
        }
    }

    // --- What is selected --------------------------------------------------

    fn selection(&self) -> &RowSet {
        match self.as_list {
            true => &self.table.selection,
            false => &self.grid.selection,
        }
    }

    fn clear_selection(&mut self) {
        self.grid.selection.clear();
        self.table.selection.clear();
        self.about = None;
    }

    /// The paths that a command is about.
    fn targets(&self) -> Vec<String> {
        match (self.part, &self.project, &self.listed) {
            (Part::Folders, Some(project), _) => (self.tree.selected())
                .filter_map(|key| project.folders.path(key))
                .filter(|path| !path.is_empty())
                .map(str::to_owned)
                .collect(),
            (Part::Files, _, Some(listed)) => (self.selection().iter())
                .filter_map(|row| Some(listed.rows.get(row)?.path().to_owned()))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The row the keyboard is on.
    fn cursor(&self) -> Option<usize> {
        match self.as_list {
            true => self.table.cursor(),
            false => self.grid.cursor(),
        }
    }

    // --- Changes -----------------------------------------------------------

    /// Find out what a task changes. Then it is done, or the person is asked.
    fn plan(&mut self, task: Task) {
        if !self.busy {
            self.busy = true;
            self.order(Order::Plan(task));
        }
    }

    fn rename(&mut self, path: &str, name: &str) {
        let to = joined(folder_of(path), name);
        self.plan(Task::Move(vec![(path.to_owned(), to)]));
    }

    /// Move files and folders into a folder.
    fn move_into(&mut self, paths: &[String], folder: &str) {
        let moves: Vec<(String, String)> = (paths.iter())
            .filter(|path| folder_of(path) != folder)
            .map(|path| (path.clone(), joined(folder, name_of(path))))
            .collect();
        if !moves.is_empty() {
            self.plan(Task::Move(moves));
        }
    }

    /// Copy files and folders into a folder.
    fn copy_into(&mut self, paths: Vec<String>, folder: &str) {
        if !self.busy && !paths.is_empty() {
            self.busy = true;
            let task = Task::Copy(paths, folder.to_owned());
            self.order(Order::Go(task, None));
        }
    }

    /// Bring files and folders from anywhere on the disk into the folder that shows. What they
    /// need comes along.
    pub fn bring_in(&mut self, paths: Vec<PathBuf>) {
        let folder = self.wanted.folder.clone();
        self.bring_into(paths, &folder);
    }

    fn bring_into(&mut self, paths: Vec<PathBuf>, folder: &str) {
        if paths.is_empty() {
            return;
        }
        // Those that wait already are for the folder that showed then.
        if self.arriving.is_empty() {
            folder.clone_into(&mut self.arriving_in);
        }
        self.arriving.extend(paths);
        self.more_arrive = true;
    }

    /// Many files that were dropped together can arrive over several frames.
    fn take_arrivals(&mut self, ctx: &Context) {
        if self.arriving.is_empty() || self.busy {
            return;
        }
        if std::mem::take(&mut self.more_arrive) {
            ctx.request_repaint();
            return;
        }
        self.busy = true;
        let paths = std::mem::take(&mut self.arriving);
        let task = Task::Import(paths, std::mem::take(&mut self.arriving_in));
        self.order(Order::Go(task, None));
    }

    /// Make a folder where the person is, and let them type its name.
    fn new_folder(&mut self) {
        let Some(project) = &self.project else {
            return;
        };
        let there = match self.part {
            Part::Folders => (self.tree.cursor()).and_then(|key| project.folders.path(key)),
            Part::Files => None,
        };
        let folder = there.unwrap_or(&self.wanted.folder).to_owned();
        let taken = |path: &String| {
            let catalog = &project.catalog;
            catalog.has_folder(path) || catalog.get(path).is_some()
        };
        let mut names = (2..).map(|number| joined(&folder, &format!("New Folder {number}")));
        let mut path = joined(&folder, "New Folder");
        if taken(&path) {
            path = names.find(|path| !taken(path)).unwrap_or(path);
        }
        if self.busy {
            return;
        }
        self.busy = true;
        self.go_to(&folder);
        self.stop_searching();
        self.ask_for_list();
        self.part = Part::Files;
        self.show_next = vec![path.clone()];
        self.rename_next = Some(path.clone());
        self.order(Order::Go(Task::NewFolder(path), None));
    }
}
