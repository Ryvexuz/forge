//! In-app folder list that fills the typed path prompt (W17-I).
//!
//! [`FileBrowser`] is the listing and selection model. The
//! [`DesktopStudioApp`] methods at the bottom connect it to the open path
//! request: picking a row only rewrites the prompt text, so submitting,
//! validation and overwrite confirmation stay with the prompt.
//!
//! Keys: Up/Down and PageUp/PageDown move, Home/End jump, Enter activates,
//! Right opens a folder, Left goes up, typing filters by name (a filter that
//! starts with `.` also shows hidden files), Backspace edits the filter and
//! then goes up, `*` toggles hidden files, Escape returns to the prompt.
//! A click activates a row or footer button and the wheel scrolls.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, mpsc};

use crate::background_jobs::{
    BackgroundComputePool, BackgroundJobObserver, BackgroundJobOutcome, BackgroundJobPhase,
};
use crate::modes_ui::{UiRect, draw_button};
use crate::path_requests::{MAX_PATH_CHARS, PathRequestKind, PathRequestPhase};
use crate::viewport::rgb;
use crate::win32_host::HostEvent;
use crate::{DesktopStudioApp, SessionIdentity};

/// Most directory entries read from one folder, so a huge folder cannot stall
/// the UI thread or grow without bound.
pub const MAX_ENTRIES: usize = 10_000;

/// Rows shown at once.
pub const VISIBLE_ROWS: usize = 12;

const PANEL: UiRect = UiRect::new(300, 80, 680, 560);
const LIST_TOP: i32 = 176;
const ROW_HEIGHT: i32 = 28;
const PARENT_BUTTON: UiRect = UiRect::new(330, 580, 180, 40);
const HIDDEN_BUTTON: UiRect = UiRect::new(530, 580, 220, 40);
const CANCEL_BUTTON: UiRect = UiRect::new(770, 580, 180, 40);

/// Screen rectangle of the `slot`th visible row, shared by drawing and clicks.
#[must_use]
pub const fn row_rect(slot: usize) -> UiRect {
    UiRect::new(330, LIST_TOP + slot as i32 * ROW_HEIGHT, 620, ROW_HEIGHT)
}

/// Footer buttons that can be clicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FooterButton {
    Parent,
    Hidden,
    Cancel,
}

impl FooterButton {
    #[must_use]
    pub const fn rect(self) -> UiRect {
        match self {
            Self::Parent => PARENT_BUTTON,
            Self::Hidden => HIDDEN_BUTTON,
            Self::Cancel => CANCEL_BUTTON,
        }
    }
}

/// What a listed row stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    /// Put the current folder (and the suggested file name) in the prompt.
    UseFolder,
    /// Go up one level, or to the drive list from a drive root.
    Parent,
    /// A drive or filesystem root.
    Root,
    Folder,
    File,
}

/// One row of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub kind: RowKind,
    pub label: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug)]
struct Entry {
    name: String,
    sort_key: String,
    path: PathBuf,
    is_dir: bool,
    hidden: bool,
}

/// Actions that can change the folder. The same navigation rules apply to
/// synchronous callers and to the window, which defers filesystem access.
enum Navigation {
    Up,
    Enter(PathBuf),
    Fill(PathBuf),
    Stay,
}

/// Result of activating a row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Activation {
    /// The list changed (or nothing happened); the browser stays open.
    Stay,
    /// Put this text in the path prompt.
    Fill(String),
}

/// Drive roots that `exists` reports, `A:\` through `Z:\`.
pub fn drive_roots(exists: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    (b'A'..=b'Z')
        .map(|letter| format!("{}:\\", char::from(letter)))
        .filter(|root| exists(root))
        .map(PathBuf::from)
        .collect()
}

/// The filesystem roots of this computer.
#[must_use]
pub fn system_roots() -> Vec<PathBuf> {
    if cfg!(windows) {
        drive_roots(|root| Path::new(root).is_dir())
    } else {
        vec![PathBuf::from("/")]
    }
}

/// Folder list state: the current folder, its bounded listing and selection.
#[derive(Clone, Debug)]
pub struct FileBrowser {
    /// `None` while the drive list is shown.
    folder: Option<PathBuf>,
    roots: Vec<PathBuf>,
    entries: Vec<Entry>,
    rows: Vec<Row>,
    selected: usize,
    scroll: usize,
    filter: String,
    show_hidden: bool,
    truncated: bool,
    skipped: usize,
    listing_error: Option<String>,
    message: Option<String>,
    /// File name offered with "use this folder" when saving.
    file_name: String,
    for_write: bool,
    loading: bool,
}

impl FileBrowser {
    /// Lists `folder`. `for_write` adds the "use this folder" row, which keeps
    /// `file_name`.
    #[must_use]
    pub fn open(
        folder: impl Into<PathBuf>,
        roots: Vec<PathBuf>,
        for_write: bool,
        file_name: impl Into<String>,
        show_hidden: bool,
    ) -> Self {
        let mut browser = Self::empty(for_write, show_hidden);
        browser.roots = roots;
        browser.file_name = file_name.into();
        browser.enter(Some(folder.into()), None);
        browser
    }

    fn empty(for_write: bool, show_hidden: bool) -> Self {
        Self {
            folder: None,
            roots: Vec::new(),
            entries: Vec::new(),
            rows: Vec::new(),
            selected: 0,
            scroll: 0,
            filter: String::new(),
            show_hidden,
            truncated: false,
            skipped: 0,
            listing_error: None,
            message: None,
            file_name: String::new(),
            for_write,
            loading: false,
        }
    }

    #[must_use]
    pub fn folder(&self) -> Option<&Path> {
        self.folder.as_deref()
    }

    #[must_use]
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    #[must_use]
    pub fn selected(&self) -> usize {
        self.selected
    }

    #[must_use]
    pub fn selected_row(&self) -> Option<&Row> {
        self.rows.get(self.selected)
    }

    /// Index of the first visible row.
    #[must_use]
    pub fn scroll(&self) -> usize {
        self.scroll
    }

    #[must_use]
    pub fn filter(&self) -> &str {
        &self.filter
    }

    #[must_use]
    pub fn show_hidden(&self) -> bool {
        self.show_hidden
    }

    /// `true` when the folder held more than [`MAX_ENTRIES`] entries.
    #[must_use]
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// Error from the last action, or from reading the folder.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.message.as_deref().or(self.listing_error.as_deref())
    }

    /// Explains an empty or partial list; `None` when there is nothing to say.
    #[must_use]
    pub fn notice(&self) -> Option<String> {
        if self.loading {
            return Some("Reading folder…".into());
        }
        if let Some(error) = self.error() {
            return Some(error.to_string());
        }
        if self.truncated {
            return Some(format!(
                "Large folder: only {MAX_ENTRIES} entries read. Type the path for others."
            ));
        }
        if self.skipped > 0 {
            return Some(format!("{} entries could not be read", self.skipped));
        }
        let listed = self
            .rows
            .iter()
            .any(|r| matches!(r.kind, RowKind::Folder | RowKind::File | RowKind::Root));
        if listed {
            None
        } else if !self.filter.is_empty() {
            Some("No names match the filter".into())
        } else if !self.entries.is_empty() {
            Some("Only hidden files here (* shows them)".into())
        } else {
            Some("Empty folder".into())
        }
    }

    /// Moves the selection by `delta` rows, stopping at either end.
    pub fn move_selection(&mut self, delta: isize) {
        self.select(self.selected.saturating_add_signed(delta));
    }

    /// Selects row `index`, clamped to the list, and scrolls it into view.
    pub fn select(&mut self, index: usize) {
        self.message = None;
        self.selected = index.min(self.rows.len().saturating_sub(1));
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + VISIBLE_ROWS {
            self.scroll = self.selected + 1 - VISIBLE_ROWS;
        }
    }

    /// Adds a character to the name filter.
    pub fn push_filter(&mut self, ch: char) {
        if ch.is_control() || self.filter.chars().count() >= 255 {
            return;
        }
        self.filter.push(ch);
        self.apply_filter();
    }

    /// Removes a filter character, or goes up when the filter is empty.
    pub fn backspace(&mut self) {
        let navigation = self.backspace_target();
        self.follow(navigation);
    }

    fn backspace_target(&mut self) -> Navigation {
        if self.filter.pop().is_some() {
            self.apply_filter();
            Navigation::Stay
        } else {
            Navigation::Up
        }
    }

    pub fn toggle_hidden(&mut self) {
        self.show_hidden = !self.show_hidden;
        let keep = self.selected_row().map(|row| (row.kind, row.path.clone()));
        self.rebuild_rows();
        self.reselect(keep);
    }

    fn is_root(&self, folder: &Path) -> bool {
        folder.parent().is_none() || self.roots.iter().any(|root| root == folder)
    }

    /// Where "up" leads: `Some(None)` is the drive list.
    fn up_target(&self) -> Option<Option<PathBuf>> {
        let folder = self.folder.as_deref()?;
        if !self.is_root(folder) {
            return Some(folder.parent().map(Path::to_path_buf));
        }
        let only_root = self.roots.len() == 1 && self.roots[0] == folder;
        (!only_root && !self.roots.is_empty()).then_some(None)
    }

    /// Goes up one level and selects the folder just left.
    pub fn go_up(&mut self) {
        self.follow(Navigation::Up);
    }

    /// Opens the selected folder; files and special rows are left alone.
    pub fn open_selected_folder(&mut self) {
        self.follow(self.selected_target(true));
    }

    /// Enter or click on the selected row.
    pub fn activate(&mut self) -> Activation {
        self.follow(self.selected_target(false))
    }

    fn selected_target(&self, folders_only: bool) -> Navigation {
        let Some(row) = self.selected_row() else {
            return Navigation::Stay;
        };
        match row.kind {
            RowKind::Folder | RowKind::Root => Navigation::Enter(row.path.clone()),
            _ if folders_only => Navigation::Stay,
            RowKind::Parent => Navigation::Up,
            RowKind::File => Navigation::Fill(row.path.clone()),
            RowKind::UseFolder => {
                // Joining an empty name leaves a trailing separator, so the
                // prompt asks for a file name.
                Navigation::Fill(row.path.join(&self.file_name))
            }
        }
    }

    fn follow(&mut self, navigation: Navigation) -> Activation {
        self.navigate(navigation, Self::enter)
    }

    fn navigate(
        &mut self,
        navigation: Navigation,
        enter: impl FnOnce(&mut Self, Option<PathBuf>, Option<PathBuf>),
    ) -> Activation {
        match navigation {
            Navigation::Stay => {}
            Navigation::Fill(path) => return self.fill(&path),
            Navigation::Up => {
                if let Some(target) = self.up_target() {
                    let left = self.folder.clone();
                    enter(self, target, left);
                }
            }
            Navigation::Enter(path) => enter(self, Some(path), None),
        }
        Activation::Stay
    }

    fn fill(&mut self, path: &Path) -> Activation {
        let problem = match path.to_str() {
            None => Some("This name is not valid Unicode and cannot go in the path prompt"),
            Some(text) if text.chars().count() > MAX_PATH_CHARS => {
                Some("This path is too long for the path prompt")
            }
            // The prompt trims its text, which would name a different file.
            Some(text) if text.trim() != text || text.chars().any(char::is_control) => {
                Some("This name cannot be entered in the path prompt")
            }
            Some(text) => return Activation::Fill(text.to_string()),
        };
        self.message = problem.map(str::to_string);
        Activation::Stay
    }

    /// Shows `folder` (or the drive list), selecting `came_from` if listed.
    fn enter(&mut self, folder: Option<PathBuf>, came_from: Option<PathBuf>) {
        self.reset_folder(folder);
        self.read_folder(|| false);
        self.show_listing(came_from);
    }

    fn reset_folder(&mut self, folder: Option<PathBuf>) {
        self.folder = folder;
        self.entries.clear();
        self.rows.clear();
        self.scroll = 0;
        self.selected = 0;
        self.filter.clear();
        self.truncated = false;
        self.skipped = 0;
        self.listing_error = None;
        self.message = None;
    }

    fn show_listing(&mut self, came_from: Option<PathBuf>) {
        self.loading = false;
        self.rebuild_rows();
        let keep = came_from.map(|path| {
            let kind = if self.folder.is_some() {
                RowKind::Folder
            } else {
                RowKind::Root
            };
            (kind, path)
        });
        self.reselect(keep);
    }

    fn read_folder(&mut self, cancelled: impl Fn() -> bool) {
        let Some(folder) = self.folder.as_deref() else {
            return;
        };
        let listing = match fs::read_dir(folder) {
            Ok(listing) => listing,
            Err(error) => {
                self.listing_error = Some(format!("Cannot open this folder: {error}"));
                return;
            }
        };
        for (seen, item) in listing.enumerate() {
            if cancelled() {
                return;
            }
            if seen >= MAX_ENTRIES {
                self.truncated = true;
                break;
            }
            let Ok(item) = item else {
                self.skipped += 1;
                continue;
            };
            let path = item.path();
            let is_dir = match item.file_type() {
                Ok(kind) if kind.is_symlink() => path.is_dir(),
                Ok(kind) => kind.is_dir(),
                Err(_) => {
                    self.skipped += 1;
                    continue;
                }
            };
            let name = item.file_name().to_string_lossy().into_owned();
            self.entries.push(Entry {
                sort_key: name.to_lowercase(),
                hidden: is_hidden(&name, &item),
                name,
                path,
                is_dir,
            });
        }
        self.entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.sort_key.cmp(&b.sort_key))
                .then_with(|| a.name.cmp(&b.name))
        });
    }

    fn rebuild_rows(&mut self) {
        // Filter edits and hidden-file toggles during a read must not expose
        // the previous rows or a selectable, unverified save destination.
        if self.loading {
            return;
        }
        let mut rows = Vec::new();
        if let Some(folder) = self.folder.as_ref() {
            if self.for_write {
                rows.push(Row {
                    kind: RowKind::UseFolder,
                    label: "[use this folder]".into(),
                    path: folder.clone(),
                });
            }
            if let Some(target) = self.up_target() {
                rows.push(Row {
                    kind: RowKind::Parent,
                    label: "[up one level]".into(),
                    path: target.unwrap_or_default(),
                });
            }
            let needle = self.filter.to_lowercase();
            let hidden = self.show_hidden || needle.starts_with('.');
            rows.extend(
                self.entries
                    .iter()
                    .filter(|e| (hidden || !e.hidden) && e.sort_key.contains(&needle))
                    .map(|e| Row {
                        kind: if e.is_dir {
                            RowKind::Folder
                        } else {
                            RowKind::File
                        },
                        label: e.name.clone(),
                        path: e.path.clone(),
                    }),
            );
        } else {
            let needle = self.filter.to_lowercase();
            rows.extend(self.roots.iter().filter_map(|root| {
                let label = root.display().to_string();
                label.to_lowercase().contains(&needle).then(|| Row {
                    kind: RowKind::Root,
                    label,
                    path: root.clone(),
                })
            }));
        }
        self.rows = rows;
    }

    fn apply_filter(&mut self) {
        self.message = None;
        self.rebuild_rows();
        self.reselect(None);
    }

    /// Selects `keep` if still listed, else the first useful row.
    fn reselect(&mut self, keep: Option<(RowKind, PathBuf)>) {
        let found = keep.and_then(|(kind, path)| {
            self.rows
                .iter()
                .position(|r| r.kind == kind && r.path == path)
        });
        let first_match = || {
            self.rows.iter().position(|r| {
                matches!(r.kind, RowKind::Folder | RowKind::File | RowKind::Root)
                    || (r.kind == RowKind::UseFolder && self.filter.is_empty())
            })
        };
        let index = found.or_else(first_match).unwrap_or(0);
        self.scroll = 0;
        self.select(index);
    }
}

fn is_hidden(name: &str, item: &fs::DirEntry) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        if item
            .metadata()
            .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0)
        {
            return true;
        }
    }
    #[cfg(not(windows))]
    let _ = item;
    name.starts_with('.')
}

/// The folder to list and the file name to keep for the prompt text `raw`.
fn start_location(raw: &str) -> (PathBuf, String) {
    let text = raw.trim();
    let text = ['"', '\'']
        .iter()
        .find_map(|&q| text.strip_prefix(q)?.strip_suffix(q))
        .unwrap_or(text);
    let current = || std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    if text.is_empty() {
        return (absolute(&current()), String::new());
    }
    let path = absolute(Path::new(text));
    let names_folder = text.ends_with(std::path::is_separator) || path.is_dir();
    let (wanted, name) = match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if !names_folder => {
            (parent, name.to_string_lossy().into_owned())
        }
        _ => (path.as_path(), String::new()),
    };
    let folder = wanted
        .ancestors()
        .find(|a| a.is_dir())
        .map_or_else(|| absolute(&current()), Path::to_path_buf);
    (folder, name)
}

/// Absolute form of `path`, resolving `..` through the filesystem.
fn absolute(path: &Path) -> PathBuf {
    let full = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if !full.components().any(|c| c == Component::ParentDir) {
        return full;
    }
    match foundation::path::canonicalize(&full) {
        Ok(real) => match real.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
            Some(plain) if plain.get(1..2) == Some(":") => PathBuf::from(plain),
            _ => real,
        },
        Err(_) => full,
    }
}

/// Each visit owns its own one-shot reply. Retiring the request drops the
/// receiver, including when a path is revisited before its first read returns.
struct PendingRead {
    worker: BackgroundJobObserver,
    reply: mpsc::Receiver<FileBrowser>,
}

impl std::fmt::Debug for PendingRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("PendingRead")
            .field(&self.worker.job_id())
            .finish()
    }
}

impl PendingRead {
    /// Initial path resolution, Windows drive discovery and directory entry
    /// metadata can all touch a remote volume. Keep all three on the worker.
    fn start(
        pool: &mut BackgroundComputePool,
        browser: &mut FileBrowser,
        prompt: Option<String>,
        came_from: Option<PathBuf>,
    ) -> Option<Self> {
        browser.loading = true;
        let mut listing = FileBrowser::empty(browser.for_write, browser.show_hidden);
        listing.folder.clone_from(&browser.folder);
        listing.file_name.clone_from(&browser.file_name);
        listing.roots.clone_from(&browser.roots);
        let (send, reply) = mpsc::channel();
        let worker = pool.spawn_observed_job("Read folder", move |ctx| {
            if let Some(raw) = prompt {
                let (folder, name) = start_location(&raw);
                if ctx.is_cancelled() {
                    return Err("cancelled".into());
                }
                listing.folder = Some(folder);
                listing.file_name = name;
                listing.roots = system_roots();
            }
            if ctx.is_cancelled() {
                return Err("cancelled".into());
            }
            listing.read_folder(|| ctx.is_cancelled());
            if ctx.is_cancelled() {
                return Err("cancelled".into());
            }
            listing.show_listing(came_from);
            let status = match &listing.listing_error {
                Some(error) => Err(error.clone()),
                None => Ok("Folder read".to_string()),
            };
            send.send(listing)
                .map_err(|_| "folder closed".to_string())?;
            status
        });
        match worker {
            Ok(worker) => Some(Self { worker, reply }),
            Err(error) => {
                browser.loading = false;
                browser.listing_error = Some(error);
                None
            }
        }
    }

    fn cancel(pending: &mut Option<Self>, pool: &BackgroundComputePool) {
        if let Some(read) = pending.take() {
            pool.request_cancel(read.worker.job_id());
        }
    }
}

/// The browser while it is open over a path request.
#[derive(Debug)]
struct Session {
    browser: FileBrowser,
    kind: PathRequestKind,
    prompt_text: String,
    request: Arc<()>,
    owner: SessionIdentity,
    pending: Option<PendingRead>,
}

/// Browser state held by the app.
#[derive(Debug, Default)]
pub struct State {
    session: Option<Session>,
    /// Remembered between openings.
    show_hidden: bool,
    /// Set only for the duration of ordinary window event dispatch.
    pub(crate) window_input: bool,
}

impl DesktopStudioApp {
    /// The open folder list, while its path request is still being edited.
    #[must_use]
    pub fn file_browser(&self) -> Option<&FileBrowser> {
        let session = self.file_browser.session.as_ref()?;
        let request = self.path_requests.active()?;
        (session.owner == self.session_identity
            && Arc::ptr_eq(&session.request, &self.path_requests.identity)
            && request.kind == session.kind
            && request.text == session.prompt_text
            && request.phase == PathRequestPhase::Editing)
            .then_some(&session.browser)
    }

    /// Opens the folder list at the prompt's current path. Returns `false`
    /// when no path request is being edited.
    pub fn open_file_browser(&mut self) -> bool {
        let Some(request) = self.path_requests.active() else {
            return false;
        };
        if request.phase != PathRequestPhase::Editing {
            return false;
        }
        if let Some(previous) = self.file_browser.session.as_mut() {
            PendingRead::cancel(&mut previous.pending, &self.bg_pool);
        }
        let mut pending = None;
        let browser = if self.file_browser.window_input {
            let mut model =
                FileBrowser::empty(request.kind.is_write(), self.file_browser.show_hidden);
            pending = PendingRead::start(
                &mut self.bg_pool,
                &mut model,
                Some(request.text.clone()),
                None,
            );
            model
        } else {
            let (folder, name) = start_location(&request.text);
            FileBrowser::open(
                folder,
                system_roots(),
                request.kind.is_write(),
                name,
                self.file_browser.show_hidden,
            )
        };
        self.file_browser.session = Some(Session {
            browser,
            kind: request.kind,
            prompt_text: request.text.clone(),
            request: Arc::clone(&self.path_requests.identity),
            owner: self.session_identity.clone(),
            pending,
        });
        true
    }

    /// Closes the folder list, leaving the prompt as it was.
    pub fn close_file_browser(&mut self) {
        if let Some(mut session) = self.file_browser.session.take() {
            PendingRead::cancel(&mut session.pending, &self.bg_pool);
        }
    }

    /// Adopt only after dispatch, so an input batch cannot click a row that
    /// arrived after the frame the user saw. An empty batch makes progress too.
    pub(crate) fn poll_file_browser(&mut self) {
        if self.file_browser().is_none() {
            self.close_file_browser();
            return;
        }
        let Some(session) = self.file_browser.session.as_mut() else {
            return;
        };
        let Some(read) = &session.pending else {
            return;
        };
        let BackgroundJobPhase::Finished(outcome) = read.worker.phase() else {
            return;
        };
        let current = &mut session.browser;
        current.loading = false;
        if read.worker.cancellation_requested() || outcome == BackgroundJobOutcome::Cancelled {
            current.listing_error = Some("Folder read cancelled".into());
        } else if let Ok(mut listing) = read.reply.try_recv() {
            // Preserve edits made while the directory was being enumerated.
            if !current.filter.is_empty() || current.show_hidden != listing.show_hidden {
                listing.filter = std::mem::take(&mut current.filter);
                listing.show_hidden = current.show_hidden;
                listing.apply_filter();
            }
            *current = listing;
        } else {
            current.listing_error = Some(read.worker.info().summary);
        }
        session.pending = None;
    }

    /// Handles an event for the path prompt. Returns `true` when the folder
    /// list used it; `false` leaves it to the prompt. Down opens the list.
    pub fn file_browser_event(&mut self, ev: HostEvent) -> bool {
        if self.file_browser().is_none() {
            // A cancelled or replaced request must not revive an old list.
            self.close_file_browser();
            return matches!(ev, HostEvent::TextCursorMove(1)) && self.open_file_browser();
        }
        let Some(session) = self.file_browser.session.as_mut() else {
            return false;
        };
        let browser = &mut session.browser;
        let mut navigation = Navigation::Stay;
        let mut close = false;
        match ev {
            HostEvent::Close => return false,
            HostEvent::TextEscape => close = true,
            HostEvent::TextEnter => navigation = browser.selected_target(false),
            HostEvent::TextCursorMove(delta) => browser.move_selection(match delta {
                ..=-10 => -(VISIBLE_ROWS as isize),
                10.. => VISIBLE_ROWS as isize,
                _ => delta,
            }),
            HostEvent::TextHome => browser.select(0),
            HostEvent::TextEnd => browser.select(usize::MAX),
            HostEvent::TextColMove(delta) if delta < 0 => navigation = Navigation::Up,
            HostEvent::TextColMove(_) => navigation = browser.selected_target(true),
            HostEvent::TextBackspace => navigation = browser.backspace_target(),
            HostEvent::TextChar('*') => browser.toggle_hidden(),
            HostEvent::TextChar(ch) => browser.push_filter(ch),
            HostEvent::ZoomFactor(factor) => {
                browser.move_selection(if factor < 1.0 { -3 } else { 3 });
            }
            HostEvent::ViewportPointerDown {
                x,
                y,
                right_button: false,
                ..
            } => {
                let slot = (0..VISIBLE_ROWS).find(|&slot| row_rect(slot).contains(x, y));
                if let Some(index) = slot.map(|slot| browser.scroll + slot) {
                    if index < browser.rows.len() {
                        browser.select(index);
                        navigation = browser.selected_target(false);
                    }
                } else if FooterButton::Parent.rect().contains(x, y) {
                    navigation = Navigation::Up;
                } else if FooterButton::Hidden.rect().contains(x, y) {
                    browser.toggle_hidden();
                } else if FooterButton::Cancel.rect().contains(x, y) {
                    close = true;
                }
            }
            // The list is modal: nothing else reaches the prompt or studio.
            _ => {}
        }
        self.file_browser.show_hidden = browser.show_hidden;
        let activation = browser.navigate(navigation, |model, folder, came_from| {
            PendingRead::cancel(&mut session.pending, &self.bg_pool);
            // The drive list itself is already in memory.
            if self.file_browser.window_input && folder.is_some() {
                model.reset_folder(folder);
                session.pending = PendingRead::start(&mut self.bg_pool, model, None, came_from);
            } else {
                model.enter(folder, came_from);
            }
        });
        if let Activation::Fill(text) = activation {
            self.path_requests.set_text(text);
            close = true;
        }
        if close {
            self.close_file_browser();
        }
        true
    }

    /// Draws the folder list, if open, and returns the frame hash.
    pub fn draw_file_browser(&mut self) -> u64 {
        if self.file_browser().is_none() {
            return self.framebuffer.fnv1a_hash();
        }
        let Some(session) = self.file_browser.session.as_ref() else {
            return self.framebuffer.fnv1a_hash();
        };
        let browser = &session.browser;
        let fb = &mut self.framebuffer;
        let ink = rgb(237, 242, 250);
        let muted = rgb(173, 195, 221);
        let accent = rgb(255, 188, 63);
        fb.fill_rounded_rect(PANEL.x, PANEL.y, PANEL.w, PANEL.h, 12, rgb(25, 34, 49));
        fb.stroke_rounded_rect(PANEL.x, PANEL.y, PANEL.w, PANEL.h, 12, rgb(42, 50, 68));
        fb.draw_text(330, 100, 1, session.kind.category_header(), accent);
        fb.draw_text(330, 122, 2, session.kind.title(), ink);
        let folder = browser.folder().map_or_else(
            || {
                if browser.loading {
                    "Resolving path…".into()
                } else {
                    "Drives".into()
                }
            },
            |f| f.display().to_string(),
        );
        fb.draw_text(330, 152, 1, &tail(&folder, 84), muted);
        for (slot, (index, row)) in browser
            .rows
            .iter()
            .enumerate()
            .skip(browser.scroll)
            .take(VISIBLE_ROWS)
            .enumerate()
        {
            let rect = row_rect(slot);
            if index == browser.selected {
                fb.fill_rect(rect.x, rect.y, rect.w, rect.h, rgb(52, 70, 104));
            }
            let mark = if row.kind == RowKind::Folder { "/" } else { "" };
            let label: String = row
                .label
                .chars()
                .map(|c| if c.is_control() { '?' } else { c })
                .take(80)
                .collect();
            fb.draw_text(342, rect.y + 8, 1, &format!("{label}{mark}"), ink);
        }
        if !browser.filter.is_empty() {
            let filter = format!("Filter: {}", tail(&browser.filter, 60));
            fb.draw_text(330, 522, 1, &filter, accent);
        }
        if let Some(notice) = browser.notice() {
            let notice: String = notice.chars().take(96).collect();
            let color = if browser.error().is_some() {
                rgb(255, 135, 114)
            } else {
                muted
            };
            fb.draw_text(330, 544, 1, &notice, color);
        }
        if !browser.rows.is_empty() {
            let position = format!("{} / {}", browser.selected + 1, browser.rows.len());
            fb.draw_text(860, 522, 1, &position, muted);
        }
        let hidden_label = if browser.show_hidden {
            "HIDE HIDDEN  [*]"
        } else {
            "SHOW HIDDEN  [*]"
        };
        for (button, label) in [
            (FooterButton::Parent, "UP  [LEFT]"),
            (FooterButton::Hidden, hidden_label),
            (FooterButton::Cancel, "BACK  [ESC]"),
        ] {
            draw_button(fb, button.rect(), label, muted, false);
        }
        fb.fnv1a_hash()
    }
}

/// The last `max` characters of `text`, marked when shortened.
fn tail(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let end: String = text.chars().skip(count - max).collect();
    format!("...{end}")
}
