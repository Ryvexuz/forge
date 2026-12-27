//! Keeps the catalogue of the project on a thread of its own.
//!
//! Everything that takes time with many files happens here: looking for changes, searching,
//! finding out what a move changes, and carrying it out. The screen sends an [`Order`] and gets
//! [`News`] with finished lists, which it only has to show.

use std::any::Any;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use asset_db::AssetDbError;
use asset_db::catalog::{Additions, Catalog, Entry, Found, Missing, Moves, Query, Removed, Sort};
use live_link::level_document::AssetKind;
use studio_ui::Context;

use crate::folders::{Folders, key};
use crate::foreign::{Translated, again};
use crate::kinds::{FileKind, asset_kind};
use crate::saved::{Saved, Searches};
use crate::sources::counted;
use crate::{folder_of, formats, name_of};

/// Files that a level can use, by kind.
pub type Files = BTreeMap<AssetKind, Vec<String>>;

/// The least time between two looks at the disk.
const LOOK: Duration = Duration::from_secs(2);
/// Looking takes at most one part in this many of the time.
const SHARE: u32 = 20;
/// The longest that a change by another program stays unseen, unless looking itself takes longer than that.
const MOST: Duration = Duration::from_secs(20);

/// How long to wait after a look that took so long. One that found something has also read it, which says
/// nothing about the next.
fn pause(took: Duration, changed: bool) -> Duration {
    if changed {
        LOOK
    } else {
        LOOK.max((took * SHARE).min(MOST))
    }
}

/// Which files to show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wanted {
    pub folder: String,
    pub text: String,
    pub kind: Option<FileKind>,
    pub label: Option<String>,
    pub show: Show,
    pub order: By,
    pub descending: bool,
}

impl Wanted {
    /// Whether it looks for files, in all folders below, instead of listing one folder.
    pub fn searches(&self) -> bool {
        !self.text.trim().is_empty()
            || self.kind.is_some()
            || self.label.is_some()
            || self.show != Show::All
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Show {
    #[default]
    All,
    Unused,
    /// Files that need one that is not there.
    Incomplete,
    /// Files that could not be read.
    Damaged,
}

impl Show {
    pub const ALL: [Self; 4] = [Self::All, Self::Unused, Self::Incomplete, Self::Damaged];

    pub const fn name(self) -> &'static str {
        match self {
            Self::All => "All files",
            Self::Unused => "Unused",
            Self::Incomplete => "Needs missing files",
            Self::Damaged => "Cannot be read",
        }
    }

    const fn query(self) -> &'static str {
        match self {
            Self::All => "",
            Self::Unused => "is:unused",
            Self::Incomplete => "is:missing",
            Self::Damaged => "is:broken",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum By {
    /// The best match while words are searched for, and the name otherwise.
    #[default]
    Best,
    Name,
    Kind,
    Size,
    Changed,
    Folder,
}

impl By {
    pub const ALL: [Self; 6] = [
        Self::Best,
        Self::Name,
        Self::Kind,
        Self::Size,
        Self::Changed,
        Self::Folder,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Best => "Best match",
            Self::Name => "Name",
            Self::Kind => "Kind",
            Self::Size => "Size",
            Self::Changed => "Changed",
            Self::Folder => "Folder",
        }
    }
}

/// Something that changes the project. Each one can be undone.
#[derive(Clone, Debug, PartialEq)]
pub enum Task {
    /// Files and folders, old path first.
    Move(Vec<(String, String)>),
    /// Use another file instead of a missing one, missing path first.
    Repair(String, String),
    NewFolder(String),
    /// Copies of files and folders in a folder.
    Copy(Vec<String>, String),
    /// Files and folders from anywhere on the disk, into a folder.
    Import(Vec<PathBuf>, String),
    /// Files from elsewhere once more, because they have changed there.
    Again(Vec<String>),
    Delete(Vec<String>),
    /// What was deleted, by its id.
    Restore(String),
    Label {
        paths: Vec<String>,
        label: String,
        on: bool,
    },
    /// Other saved searches than before, and what was done to them.
    Save(Vec<Saved>, String),
}

/// What a [`Task`] would do.
#[derive(Clone, Debug)]
pub struct Plan {
    pub task: Task,
    pub moves: Moves,
    /// Files whose references will be changed, by the path they have now.
    pub updated: Vec<String>,
    /// Files that will miss something afterwards, with the reason.
    pub broken: Vec<(String, String)>,
    /// How many files it moves or deletes, and their size.
    pub files: usize,
    pub bytes: u64,
}

pub enum Order {
    List(Wanted),
    /// Say what a task would do, without doing it.
    Plan(Task),
    /// Do it. Moves come with their plan.
    Go(Task, Option<Moves>),
    Undo,
    Redo,
    /// Delete for good what was deleted before.
    GiveUp(String),
    /// Look at the disk now. The number comes back when that is done.
    Look(u64),
    Found {
        generation: u64,
        took: Duration,
        found: Result<Found, String>,
    },
    /// Taking large lists apart takes time as well.
    Drop(Box<dyn Any + Send>),
    Quit,
}

/// What a finished [`Task`] did.
#[derive(Clone, Debug, Default)]
pub struct Done {
    /// For people. Empty if it shows by itself.
    pub said: String,
    /// Something new, and not a step back or forth.
    pub fresh: bool,
    /// Files and folders to go to.
    pub show: Vec<String>,
    /// Files with a new path, old path first.
    pub moved: Vec<(String, String)>,
    /// Files with new content, by their new path.
    pub changed: Vec<String>,
    /// What people should know about new files.
    pub report: Option<Box<Report>>,
}

/// What happened when files were added, if that was not simply all of them.
#[derive(Clone, Debug)]
pub struct Report {
    pub title: String,
    /// Whether there is something to take back.
    pub added: bool,
    /// Its lists. The files are not in it.
    pub about: Additions,
    /// What is different from the files that came, by the name of the new one.
    pub notes: Vec<(String, String)>,
}

impl Report {
    fn new(title: &str, about: &Additions, notes: Vec<(String, String)>) -> Option<Box<Self>> {
        let worth_it = !about.renamed.is_empty()
            || !about.same.is_empty()
            || !about.brought.is_empty()
            || !about.skipped.is_empty()
            || !about.missing.is_empty()
            || !about.damaged.is_empty()
            || !notes.is_empty();
        worth_it.then(|| {
            Box::new(Self {
                title: title.to_owned(),
                added: !about.is_empty(),
                about: about.clone().without_files(),
                notes,
            })
        })
    }
}

pub enum News {
    Project(Arc<Project>),
    Listed(Arc<Listed>),
    Planned(Box<Plan>),
    Done(Done),
    /// A task was not done.
    Failed(String),
    /// The project cannot be read.
    Problem(Option<String>),
    Looked(u64),
}

/// What undoing or redoing would do.
#[derive(Clone, Debug)]
pub struct NextStep {
    pub title: String,
    /// Files that move or are rewritten, by their path now.
    pub touches: Vec<String>,
    /// Files and folders that go.
    pub deletes: Vec<String>,
}

/// Everything about the project at one moment.
pub struct Project {
    pub catalog: Catalog,
    pub folders: Folders,
    pub by_kind: Files,
    /// Labels in use, with the number of files.
    pub labels: Vec<(String, usize)>,
    pub searches: Vec<Saved>,
    pub missing: Vec<Missing>,
    pub unused: usize,
    pub deleted: Vec<Removed>,
    /// What undoing and redoing would do.
    pub undo: Option<NextStep>,
    pub redo: Option<NextStep>,
}

#[derive(Clone, Debug)]
pub enum Row {
    Folder(String),
    File(Arc<Entry>),
}

impl Row {
    pub fn path(&self) -> &str {
        match self {
            Self::Folder(path) => path,
            Self::File(entry) => &entry.path,
        }
    }

    pub fn name(&self) -> &str {
        name_of(self.path())
    }
}

/// The files to show, in order.
pub struct Listed {
    pub revision: u64,
    pub wanted: Wanted,
    pub rows: Vec<Row>,
    /// Why the search is not understood.
    pub problem: Option<String>,
    places: HashMap<u64, u32>,
}

impl Listed {
    pub fn place(&self, path: &str) -> Option<usize> {
        let place = *self.places.get(&key(path))? as usize;
        (self.rows[place].path() == path).then_some(place)
    }
}

/// The end of the screen.
pub struct Librarian {
    orders: Sender<Order>,
    news: Receiver<News>,
}

impl Librarian {
    pub fn new(ctx: &Context, root: &Path) -> Self {
        let (orders, inbox) = channel();
        let (outbox, news) = channel();
        let work = Work {
            root: root.to_path_buf(),
            ctx: ctx.clone(),
            orders: orders.clone(),
            news: outbox,
            catalog: None,
            searches: Searches::default(),
            generation: 0,
            looking: false,
            look_again: false,
            looks: Looks::default(),
            next_look: Instant::now(),
            revision: 0,
            wanted: Wanted::default(),
            publish: false,
            list: false,
            undo: Vec::new(),
            redo: Vec::new(),
            told: HashSet::new(),
            notes: Vec::new(),
        };
        threads::spawn_beside("librarian", move || work.run(&inbox)).expect("a thread for files");
        Self { orders, news }
    }

    pub fn order(&self, order: Order) {
        // It only stops when this end goes away.
        let _ = self.orders.send(order);
    }

    pub fn news(&self) -> Option<News> {
        self.news.try_recv().ok()
    }
}

impl Drop for Librarian {
    fn drop(&mut self) {
        self.order(Order::Quit);
    }
}

/// Something to do, and once done, its opposite.
enum Step {
    Moves(Moves),
    Remove(Vec<String>),
    Restore(String),
    Label {
        paths: Vec<String>,
        label: String,
        on: bool,
    },
    Save(Vec<Saved>),
}

struct Undoable {
    title: String,
    step: Step,
}

/// Which looks someone waits for.
#[derive(Default)]
struct Looks {
    asked: u64,
    /// Asked before the look that is under way began.
    under_way: u64,
    answered: u64,
}

struct Work {
    root: PathBuf,
    ctx: Context,
    orders: Sender<Order>,
    news: Sender<News>,
    catalog: Option<Catalog>,
    searches: Searches,
    /// Raised by every own change. A look that began before knows nothing of it.
    generation: u64,
    looking: bool,
    look_again: bool,
    looks: Looks,
    next_look: Instant,
    revision: u64,
    wanted: Wanted,
    /// The screen has to hear about the project, and about the list.
    publish: bool,
    list: bool,
    undo: Vec<Undoable>,
    redo: Vec<Undoable>,
    /// What was said about models of other programs, to say it once only.
    told: HashSet<(String, String)>,
    /// What to say once the plan is carried out.
    notes: Vec<(String, String)>,
}

impl Work {
    fn run(mut self, inbox: &Receiver<Order>) {
        self.open();
        loop {
            let order = match inbox.try_recv() {
                Ok(order) => order,
                Err(TryRecvError::Disconnected) => return,
                Err(TryRecvError::Empty) => {
                    // Only now, so that fast typing is searched for once.
                    self.report();
                    let wait = if self.looking {
                        Duration::from_secs(3600)
                    } else {
                        self.next_look.saturating_duration_since(Instant::now())
                    };
                    match inbox.recv_timeout(wait) {
                        Ok(order) => order,
                        Err(RecvTimeoutError::Timeout) => {
                            self.look();
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
            };
            match order {
                Order::Quit => return,
                Order::List(wanted) => {
                    self.wanted = wanted;
                    self.list = true;
                }
                Order::Plan(task) => {
                    let news = match self.plan(task) {
                        Ok(plan) => News::Planned(Box::new(plan)),
                        Err(error) => News::Failed(error.to_string()),
                    };
                    self.tell(news);
                }
                Order::Go(task, moves) => self.go(task, moves),
                Order::Undo => self.back(true),
                Order::Redo => self.back(false),
                Order::GiveUp(id) => self.give_up(&id),
                Order::Look(number) => {
                    self.looks.asked = number;
                    if self.looking {
                        self.look_again = true;
                    } else {
                        self.look();
                    }
                }
                Order::Found {
                    generation,
                    took,
                    found,
                } => self.found(generation, took, found),
                Order::Drop(old) => drop(old),
            }
        }
    }

    fn tell(&self, news: News) {
        // The screen may be gone already.
        let _ = self.news.send(news);
        self.ctx.request_repaint();
    }

    fn open(&mut self) {
        match Catalog::open(&self.root, formats::formats(&self.root)) {
            Ok(catalog) => {
                self.catalog = Some(catalog);
                self.searches.look(&self.root);
                self.publish = true;
                self.list = true;
            }
            Err(error) => self.tell(News::Problem(Some(error.to_string()))),
        }
    }

    // --- Looking -----------------------------------------------------------

    fn look(&mut self) {
        self.looks.under_way = self.looks.asked;
        self.look_again = false;
        if self.catalog.is_none() {
            self.open();
        }
        let Some(catalog) = &self.catalog else {
            self.next_look = Instant::now() + LOOK;
            self.looked();
            return;
        };
        self.looking = true;
        let (scan, orders, generation) = (catalog.scan(), self.orders.clone(), self.generation);
        let search = move || {
            let begin = Instant::now();
            // Ends badly if a format panics, and must not end the looking with it.
            let run = std::panic::AssertUnwindSafe(|| scan.run().map_err(|e| e.to_string()));
            let found = std::panic::catch_unwind(run)
                .unwrap_or_else(|_| Err("the search for files stopped".to_owned()));
            let _ = orders.send(Order::Found {
                generation,
                took: begin.elapsed(),
                found,
            });
        };
        threads::spawn_beside("project search", search).expect("a thread for files");
    }

    fn looked(&mut self) {
        if self.looks.answered < self.looks.under_way {
            self.looks.answered = self.looks.under_way;
            // The list comes first, so whoever waited sees the files.
            self.report();
            self.tell(News::Looked(self.looks.answered));
        }
    }

    fn found(&mut self, generation: u64, took: Duration, found: Result<Found, String>) {
        self.looking = false;
        let changed = found.as_ref().is_ok_and(|found| found.changed);
        self.next_look = Instant::now() + pause(took, changed);
        if generation != self.generation {
            // Something was moved in the meantime.
            self.look();
            return;
        }
        let Some(catalog) = &mut self.catalog else {
            return;
        };
        let applied = found.and_then(|found| {
            let skipped = catalog.skipped().len();
            let changed = found.changed;
            catalog.apply(found).map_err(|e| e.to_string())?;
            Ok(changed || catalog.skipped().len() != skipped)
        });
        match applied {
            Ok(changed) => {
                self.publish |= changed | self.searches.look(&self.root);
                self.list |= changed;
                self.tell_problem(self.searches.problem.clone());
            }
            Err(problem) => self.tell_problem(Some(problem)),
        }
        self.looked();
        if self.look_again {
            self.look();
        }
    }

    fn tell_problem(&self, problem: Option<String>) {
        let _ = self.news.send(News::Problem(problem.clone()));
        if problem.is_some() {
            self.ctx.request_repaint();
        }
    }

    // --- Lists -------------------------------------------------------------

    /// Tell the screen what is different.
    fn report(&mut self) {
        let Some(catalog) = &self.catalog else {
            return;
        };
        if std::mem::take(&mut self.publish) {
            self.revision += 1;
            let searches = self.searches.list();
            let project = project(self.revision, catalog, searches, &self.undo, &self.redo);
            self.tell(News::Project(Arc::new(project)));
        }
        if std::mem::take(&mut self.list) {
            self.revision += 1;
            let listed = list(self.revision, catalog, &self.wanted);
            self.tell(News::Listed(Arc::new(listed)));
        }
    }

    // --- Changes -----------------------------------------------------------

    fn plan(&mut self, task: Task) -> Result<Plan, AssetDbError> {
        let catalog = opened(&mut self.catalog)?;
        // Plans are made from what is there now.
        let changes = catalog.refresh()?;
        if !changes.is_empty() {
            self.generation += 1;
            self.publish = true;
            self.list = true;
        }
        let mut plan = Plan {
            moves: Moves::default(),
            updated: Vec::new(),
            broken: Vec::new(),
            files: 0,
            bytes: 0,
            task,
        };
        match &plan.task {
            Task::Move(_) | Task::Repair(..) | Task::NewFolder(_) => {
                plan.moves = moves(catalog, &plan.task)?;
                plan.updated = plan.moves.updated().map(str::to_owned).collect();
                plan.updated.sort_unstable();
                plan.broken = plan.moves.refused.clone();
                plan.files = plan.moves.renames().len();
            }
            Task::Delete(paths) => {
                let files = files_of(catalog, paths);
                let mut users: Vec<(String, String)> = Vec::new();
                for file in &files {
                    let used_by = catalog.used_by(&file.path).into_iter();
                    let left = used_by.filter(|user| !is_in(&user.path, paths));
                    users.extend(left.map(|user| {
                        let reason = format!("needs {}", file.name());
                        (user.path.clone(), reason)
                    }));
                }
                users.sort_unstable();
                plan.broken = users;
                plan.files = files.len();
                plan.bytes = files.iter().map(|file| file.bytes).sum();
            }
            Task::Again(paths) => {
                let (mut new, mut notes) = (Vec::new(), Vec::new());
                for path in paths {
                    // A selection may have others in it.
                    let Some(origin) = catalog.origin_of(path) else {
                        continue;
                    };
                    match again(path, origin) {
                        Ok((version, said)) => {
                            new.push(version);
                            notes.extend(said.into_iter().map(|it| (path.clone(), it)));
                        }
                        Err(reason) => {
                            let from = origin.path.display();
                            plan.broken
                                .push((path.clone(), format!("{from}: {reason}")));
                        }
                    }
                }
                if let (true, Some((_, reason))) = (new.is_empty(), plan.broken.first()) {
                    return Err(AssetDbError::Refused(reason.clone()));
                }
                plan.files = new.len();
                plan.moves = catalog.plan_versions(new)?;
                let updated = plan.moves.updated().filter(|path| !is_in(path, paths));
                plan.updated = updated.map(str::to_owned).collect();
                notes.retain(|note| !self.told.contains(note));
                self.notes = notes;
            }
            Task::Restore(_)
            | Task::Label { .. }
            | Task::Copy(..)
            | Task::Import(..)
            | Task::Save(..) => {}
        }
        Ok(plan)
    }

    fn go(&mut self, task: Task, planned: Option<Moves>) {
        if matches!(task, Task::Copy(..) | Task::Import(..)) {
            return self.add(&task);
        }
        let notes = match task {
            Task::Again(_) => std::mem::take(&mut self.notes),
            _ => Vec::new(),
        };
        let done = opened(&mut self.catalog).and_then(|catalog| {
            let said = said(catalog, &task);
            let step = match task {
                Task::Delete(paths) => Step::Remove(paths),
                Task::Restore(id) => Step::Restore(id),
                Task::Label { paths, label, on } => {
                    // Folders stand for all files in them.
                    let files = files_of(catalog, &paths);
                    let paths = files.iter().map(|file| file.path.clone()).collect();
                    Step::Label { paths, label, on }
                }
                Task::Save(list, _) => Step::Save(list),
                task => Step::Moves(match planned {
                    Some(moves) => moves,
                    None => moves(catalog, &task)?,
                }),
            };
            let (back, done) = take(catalog, &mut self.searches, step)?;
            let fresh = true;
            let mut report = Report::new(&said, &Additions::default(), notes.clone());
            if let Some(report) = &mut report {
                report.added = true;
            }
            Ok((
                back,
                Done {
                    said,
                    fresh,
                    report,
                    ..done
                },
            ))
        });
        self.generation += 1;
        match done {
            Ok((step, done)) => {
                let title = done.said.clone();
                self.undo.push(Undoable { title, step });
                self.redo.clear();
                self.told.extend(notes);
                self.finished(done);
            }
            Err(error) => {
                self.next_look = Instant::now();
                self.tell(News::Failed(error.to_string()));
            }
        }
    }

    fn add(&mut self, task: &Task) {
        let done = opened(&mut self.catalog).and_then(|catalog| {
            catalog.refresh()?;
            // Its files are needed until they are in the project.
            let mut translated = None;
            let (plan, word, folder) = match task {
                Task::Import(paths, folder) => {
                    let new = translated.insert(Translated::new(paths));
                    let mut plan = catalog.plan_import(&new.paths, folder)?;
                    new.tell(&mut plan);
                    (plan, "Brought in", folder)
                }
                Task::Copy(paths, folder) => {
                    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
                    (catalog.plan_copy(&paths, folder)?, "Copied", folder)
                }
                _ => return Err(AssetDbError::Refused("nothing is added by this".to_owned())),
            };
            let files = plan.files().len();
            let what = match plan.files().next() {
                None if plan.is_empty() => "nothing".to_owned(),
                Some(one) if files == 1 => name_of(one).to_owned(),
                _ => counted(files, "file", "files"),
            };
            let said = match folder.as_str() {
                _ if plan.is_empty() => format!("{word} nothing"),
                "" => format!("{word} {what} to the project folder"),
                folder => format!("{word} {what} to {folder}"),
            };
            let mut done = Done {
                report: match task {
                    // People see the new names of copies anyway.
                    Task::Copy(..) if plan.missing.is_empty() && plan.damaged.is_empty() => None,
                    _ => {
                        let notes = translated.as_mut().map(|it| std::mem::take(&mut it.notes));
                        Report::new(&said, &plan, notes.unwrap_or_default())
                    }
                },
                said,
                ..Done::default()
            };
            if !plan.is_empty() {
                done.show = catalog.add(plan)?;
                done.fresh = true;
            }
            Ok(done)
        });
        self.generation += 1;
        match done {
            Ok(done) => {
                if done.fresh {
                    let step = Step::Remove(done.show.clone());
                    let title = done.said.clone();
                    self.undo.push(Undoable { title, step });
                    self.redo.clear();
                }
                self.finished(done);
            }
            Err(error) => {
                self.publish = true;
                self.list = true;
                self.next_look = Instant::now();
                self.tell(News::Failed(error.to_string()));
            }
        }
    }

    /// Undo the last change, or do it again.
    fn back(&mut self, undo: bool) {
        let stack = if undo { &mut self.undo } else { &mut self.redo };
        let Some(Undoable { title, step }) = stack.pop() else {
            return;
        };
        self.generation += 1;
        let done = opened(&mut self.catalog);
        match done.and_then(|catalog| take(catalog, &mut self.searches, step)) {
            Ok((step, mut done)) => {
                let word = if undo { "Undone" } else { "Done again" };
                done.said = format!("{word}: {title}");
                let other = if undo { &mut self.redo } else { &mut self.undo };
                other.push(Undoable { title, step });
                self.finished(done);
            }
            Err(error) => {
                // It does not fit any more, and what came before it is no different.
                self.undo.clear();
                self.redo.clear();
                self.publish = true;
                let problem = format!("This cannot be undone any more: {error}");
                self.tell(News::Failed(problem));
            }
        }
    }

    fn finished(&mut self, done: Done) {
        self.publish = true;
        self.list = true;
        // The new list first, so that what changed can be shown in it.
        self.report();
        self.tell(News::Done(done));
    }

    fn give_up(&mut self, id: &str) {
        let given = opened(&mut self.catalog).and_then(|catalog| catalog.give_up(id));
        let lost = |it: &Undoable| matches!(&it.step, Step::Restore(restored) if restored == id);
        if let Err(error) = given {
            self.tell(News::Failed(error.to_string()));
            return;
        }
        // Steps before one that is gone would meet other files than they expect.
        for stack in [&mut self.undo, &mut self.redo] {
            if let Some(last) = stack.iter().rposition(lost) {
                stack.drain(..=last);
            }
        }
        self.finished(Done {
            said: "Deleted for good".to_owned(),
            ..Done::default()
        });
    }
}

fn opened(catalog: &mut Option<Catalog>) -> Result<&mut Catalog, AssetDbError> {
    let missing = || AssetDbError::NotFound("the project folder".to_owned());
    catalog.as_mut().ok_or_else(missing)
}

fn moves(catalog: &Catalog, task: &Task) -> Result<Moves, AssetDbError> {
    match task {
        Task::Move(list) => {
            let list: Vec<(&str, &str)> = (list.iter())
                .map(|(from, to)| (from.as_str(), to.as_str()))
                .collect();
            catalog.plan_move(&list)
        }
        Task::Repair(missing, found) => catalog.plan_repair(&[(missing, found)]),
        Task::NewFolder(path) => catalog.plan_folder(path),
        _ => Ok(Moves::default()),
    }
}

/// Do a step. Returns its opposite and what it did.
fn take(
    catalog: &mut Catalog,
    searches: &mut Searches,
    step: Step,
) -> Result<(Step, Done), AssetDbError> {
    let mut done = Done::default();
    let back = match step {
        Step::Moves(moves) => {
            let new_path = |path: &str| {
                let renames = moves.renames();
                let place = renames.binary_search_by(|(from, _)| from.as_str().cmp(path));
                match place {
                    Ok(at) => renames[at].1.clone(),
                    // Those of an undo are not in order.
                    Err(_) => (renames.iter().find(|(from, _)| from == path))
                        .map_or_else(|| path.to_owned(), |(_, to)| to.clone()),
                }
            };
            done.changed = moves.updated().map(new_path).collect();
            done.moved = moves.renames().to_vec();
            done.show = shown_after(&moves);
            if done.show.is_empty() {
                done.show.clone_from(&done.changed);
            }
            let back = catalog.carry_out(moves)?;
            // The files are where they belong, so this is no reason to call it a failure. The
            // search shows that its folder is gone.
            let _ = searches.follow(catalog, &done.moved);
            Step::Moves(back)
        }
        Step::Remove(paths) => {
            let list: Vec<&str> = paths.iter().map(String::as_str).collect();
            Step::Restore(catalog.remove(&list)?)
        }
        Step::Restore(id) => {
            let removed = catalog.removed()?.into_iter().find(|it| it.id == id);
            catalog.restore(&id)?;
            let tops = removed.map(|removed| tops(&removed)).unwrap_or_default();
            done.show.clone_from(&tops);
            Step::Remove(tops)
        }
        Step::Label { paths, label, on } => {
            let list: Vec<&str> = paths.iter().map(String::as_str).collect();
            Step::Label {
                paths: catalog.set_label(&list, &label, on)?,
                label,
                on: !on,
            }
        }
        Step::Save(list) => Step::Save(searches.set(catalog, list)?),
    };
    Ok((back, done))
}

/// Folders that were made, and files that are in none of them.
fn shown_after(moves: &Moves) -> Vec<String> {
    let mut tops: Vec<String> = Vec::new();
    let files = moves.renames().iter().map(|(_, to)| to);
    for path in moves.folders().iter().chain(files) {
        if !is_in(path, &tops) {
            tops.push(path.clone());
        }
    }
    tops
}

/// What was picked when it was deleted, without everything inside of it.
fn tops(removed: &Removed) -> Vec<String> {
    let mut tops: Vec<String> = Vec::new();
    let mut folders = removed.folders.clone();
    folders.sort_unstable();
    let files = removed.files.iter().map(|(path, _)| path.clone());
    for path in folders.into_iter().chain(files) {
        if !is_in(&path, &tops) {
            tops.push(path);
        }
    }
    tops
}

/// Whether a path is one of `tops` or in one of them.
pub fn is_in(path: &str, tops: &[String]) -> bool {
    if tops.len() < 8 {
        let inside = |top: &String| {
            let rest = path.strip_prefix(top.as_str());
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        return tops.iter().any(inside);
    }
    let set: std::collections::HashSet<&str> = tops.iter().map(String::as_str).collect();
    let mut at = path;
    while !at.is_empty() {
        if set.contains(at) {
            return true;
        }
        at = folder_of(at);
    }
    false
}

fn files_of(catalog: &Catalog, paths: &[String]) -> Vec<Arc<Entry>> {
    let mut files: Vec<Arc<Entry>> = Vec::new();
    for path in paths {
        match catalog.get(path) {
            Some(entry) => files.push(entry.clone()),
            None => files.extend(catalog.inside(path).iter().cloned()),
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files.dedup_by(|a, b| a.path == b.path);
    files
}

fn said(catalog: &Catalog, task: &Task) -> String {
    let what = |paths: &mut dyn ExactSizeIterator<Item = &String>| match paths.len() {
        1 => name_of(paths.next().map_or("", String::as_str)).to_owned(),
        many => format!("{many} items"),
    };
    match task {
        Task::Move(moves) => {
            let names = what(&mut moves.iter().map(|(from, _)| from));
            let (from, to) = moves.first().cloned().unwrap_or_default();
            if moves.len() == 1 && folder_of(&from) == folder_of(&to) {
                return format!("Renamed {names} to {}", name_of(&to));
            }
            match folder_of(&to) {
                "" => format!("Moved {names} to the project folder"),
                folder => format!("Moved {names} to {folder}"),
            }
        }
        Task::Repair(missing, found) => {
            format!("Used {} instead of {}", found, name_of(missing))
        }
        Task::NewFolder(path) => format!("Made the folder {}", name_of(path)),
        // These say how many files it were, and that shows only later.
        Task::Copy(..) | Task::Import(..) => String::new(),
        Task::Again(paths) => format!("Brought in {} again", what(&mut paths.iter())),
        Task::Delete(paths) => format!("Deleted {}", what(&mut paths.iter())),
        Task::Restore(id) => {
            let removed = catalog.removed().unwrap_or_default();
            let removed = removed.iter().find(|it| it.id == *id);
            let tops = removed.map(tops).unwrap_or_default();
            format!("Restored {}", what(&mut tops.iter()))
        }
        Task::Label { label, on, .. } => {
            let word = if *on { "Added" } else { "Removed" };
            format!("{word} the label {label}")
        }
        Task::Save(_, said) => said.clone(),
    }
}

fn project(
    revision: u64,
    catalog: &Catalog,
    searches: &[Saved],
    undo: &[Undoable],
    redo: &[Undoable],
) -> Project {
    let mut by_kind = Files::new();
    for entry in catalog.entries() {
        if let Some(kind) = asset_kind(&entry.path) {
            by_kind.entry(kind).or_default().push(entry.path.clone());
        }
    }
    let labels = catalog.labels().into_iter();
    let unused = Show::Unused.query().parse::<Query>().map(|query| {
        let found = catalog.search(&query, &Sort::Best, 0);
        found.len()
    });
    let top = catalog.root().file_name();
    let next = |stack: &[Undoable]| {
        let Undoable { title, step } = stack.last()?;
        let (touches, deletes) = match step {
            Step::Moves(moves) => {
                let moved = moves.renames().iter().map(|(from, _)| from.as_str());
                let touches = moved.chain(moves.updated()).map(str::to_owned);
                (touches.collect(), Vec::new())
            }
            Step::Remove(paths) => (Vec::new(), paths.clone()),
            Step::Restore(_) | Step::Label { .. } | Step::Save(_) => Default::default(),
        };
        Some(NextStep {
            title: title.clone(),
            touches,
            deletes,
        })
    };
    Project {
        folders: Folders::new(
            revision,
            top.unwrap_or_default().to_string_lossy().into_owned(),
            catalog.folders_inside(""),
        ),
        by_kind,
        labels: labels
            .map(|(name, files)| (name.to_owned(), files))
            .collect(),
        searches: searches.to_vec(),
        missing: catalog.missing(),
        unused: unused.unwrap_or(0),
        // Without it only the way back is missing, and the files are still there.
        deleted: catalog.removed().unwrap_or_default(),
        undo: next(undo),
        redo: next(redo),
        catalog: catalog.clone(),
    }
}

pub fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |time| time.as_nanos() as u64)
}

fn list(revision: u64, catalog: &Catalog, wanted: &Wanted) -> Listed {
    // The text comes last, because a quote in it may not be closed yet.
    let kind = wanted.kind.map(FileKind::query).unwrap_or_default();
    let text = format!("{kind} {} ({}", wanted.show.query(), wanted.text);
    let (query, problem) = match text.parse::<Query>() {
        Ok(query) => (Some(query), None),
        Err(problem) => (None, Some(problem)),
    };
    let order = match wanted.order {
        By::Best if !wanted.text.trim().is_empty() => Sort::Best,
        By::Best | By::Name | By::Kind => Sort::Name,
        By::Size => Sort::Size,
        By::Changed => Sort::Changed,
        By::Folder => Sort::Path,
    };
    let found = query.map(|query| catalog.search(&query, &order, now()));
    let mut found = found.unwrap_or_default();
    if wanted.searches() {
        let inside = [wanted.folder.clone()];
        found.retain(|entry| wanted.folder.is_empty() || is_in(&entry.path, &inside));
    } else {
        found.retain(|entry| entry.folder() == wanted.folder);
    }
    if let Some(label) = &wanted.label {
        found.retain(|entry| catalog.labels_of(&entry.path).any(|it| it == label));
    }
    if wanted.order == By::Kind {
        found.sort_by_cached_key(|entry| FileKind::of(&entry.path).name());
    }
    // Large and new come first from the catalogue, but here they are at the end, as in any list.
    let largest_first = matches!(wanted.order, By::Size | By::Changed);
    if wanted.descending != largest_first {
        found.reverse();
    }
    let mut rows = Vec::with_capacity(found.len());
    if !wanted.searches() {
        let (mut folders, _) = catalog.list(&wanted.folder);
        if wanted.descending && matches!(wanted.order, By::Best | By::Name | By::Folder) {
            folders.reverse();
        }
        rows.extend(folders.into_iter().map(Row::Folder));
    }
    rows.extend(found.into_iter().map(Row::File));
    let places = rows.iter().enumerate();
    let places = places.map(|(at, row)| (key(row.path()), at as u32));
    Listed {
        revision,
        wanted: wanted.clone(),
        places: places.collect(),
        rows,
        problem,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_look_does_not_keep_the_next_one_away_for_long() {
        let seconds = Duration::from_secs;
        assert_eq!(pause(Duration::from_millis(3), false), LOOK);
        assert_eq!(pause(Duration::from_millis(500), false), seconds(10));
        assert_eq!(pause(seconds(30), false), MOST);
        // The first look reads every file of a project.
        assert_eq!(pause(seconds(30), true), LOOK);
    }

    #[test]
    fn paths_inside_of_others_are_found() {
        let few = ["a/b".to_owned(), "c.txt".to_owned()];
        let mut many = few.to_vec();
        many.extend((0..20).map(|n| format!("other/{n}")));
        for tops in [&few[..], &many[..]] {
            assert!(is_in("a/b", tops) && is_in("a/b/c/d.txt", tops) && is_in("c.txt", tops));
            assert!(!is_in("a", tops) && !is_in("a/bc", tops) && !is_in("", tops));
        }
    }
}
