//! The files of the project, to drag into the level.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use asset_db::catalog::{Catalog, Entry, Fact, Found};
use game_editor::session::kind_of;
use live_link::level_document::AssetKind;
use studio_ui::controls::property::AssetDrag;
use studio_ui::controls::search::fuzzy_match;
use studio_ui::controls::text::TextField;
use studio_ui::controls::tree::{Tree, TreeSource, TreeState};
use studio_ui::egui::DragAndDrop;
use studio_ui::{Context, Icon, Id, Palette, RichText, Ui, theme};

use crate::beside::has_editor;
use crate::inspector::{Files, file_icon};

const LEVEL: &str = "bslevel";

struct Item {
    parent: Option<u64>,
    path: String,
    /// Files only.
    kind: Option<AssetKind>,
    folder: bool,
    children: Vec<u64>,
}

/// Folders and files below the project folder, by a key made of the path.
#[derive(Default)]
struct Shown {
    version: u64,
    items: HashMap<u64, Item>,
    top: Vec<u64>,
}

fn key(path: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    hasher.finish()
}

fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

impl Shown {
    fn rebuild(&mut self, paths: &mut dyn Iterator<Item = &str>) {
        self.version += 1;
        self.items.clear();
        self.top.clear();
        for path in paths {
            let kind = kind_of(path);
            self.add(path, kind, false);
        }
        // Folders first, then by name.
        let items = &self.items;
        let order = |list: &mut Vec<u64>| {
            list.sort_by_cached_key(|key| {
                let item = &items[key];
                (!item.folder, split(&item.path).1.to_lowercase())
            });
        };
        order(&mut self.top);
        let mut sorted: Vec<(u64, Vec<u64>)> = (items.iter())
            .filter(|(_, item)| item.folder)
            .map(|(&key, item)| (key, item.children.clone()))
            .collect();
        for (_, list) in &mut sorted {
            order(list);
        }
        for (key, list) in sorted {
            if let Some(item) = self.items.get_mut(&key) {
                item.children = list;
            }
        }
    }

    fn add(&mut self, path: &str, kind: Option<AssetKind>, folder: bool) -> u64 {
        let id = key(path);
        if self.items.contains_key(&id) {
            return id;
        }
        let above = split(path).0;
        let parent = (!above.is_empty()).then(|| self.add(above, None, true));
        let item = Item {
            parent,
            path: path.to_owned(),
            kind,
            folder,
            children: Vec::new(),
        };
        self.items.insert(id, item);
        match parent.and_then(|parent| self.items.get_mut(&parent)) {
            Some(parent) => parent.children.push(id),
            None => self.top.push(id),
        }
        id
    }
}

impl TreeSource for Shown {
    type Key = u64;

    fn revision(&self) -> u64 {
        self.version
    }
    fn children(&self, parent: Option<u64>, out: &mut Vec<u64>) {
        out.extend(match parent {
            None => &self.top,
            Some(parent) => &self.items[&parent].children,
        });
    }
    fn has_children(&self, key: u64) -> bool {
        !self.items[&key].children.is_empty()
    }
    fn parent(&self, key: u64) -> Option<u64> {
        self.items.get(&key)?.parent
    }
    fn contains(&self, key: u64) -> bool {
        self.items.contains_key(&key)
    }
    fn label(&self, key: u64) -> Cow<'_, str> {
        split(&self.items[&key].path).1.into()
    }
    fn icon(&self, key: u64) -> Option<Icon> {
        let item = &self.items[&key];
        Some(match item.kind {
            _ if item.folder => Icon::Folder,
            Some(kind) => file_icon(kind),
            None if item.path.ends_with(LEVEL) => Icon::Grid,
            None => Icon::File,
        })
    }
    fn can_rename(&self, _: u64) -> bool {
        false
    }
    fn can_move(&self, _: u64) -> bool {
        false
    }
    fn can_delete(&self, _: u64) -> bool {
        false
    }
}

/// What someone did with a file.
pub enum Pick {
    Place(String),
    Open(PathBuf),
    /// A file with an editor of its own, such as an animation graph.
    Edit(String),
}

#[derive(Default)]
pub struct ProjectFiles {
    root: PathBuf,
    catalog: Option<Catalog>,
    scan: Option<Receiver<Result<Found, String>>>,
    shown: Shown,
    tree: TreeState<u64>,
    filter: String,
    filtered: String,
    /// Everything that a level can use, by kind.
    pub by_kind: Files,
    pub problem: Option<String>,
    pub id: Option<Id>,
}

impl ProjectFiles {
    /// Look for new and changed files on another thread.
    pub fn rescan(&mut self, ctx: &Context, root: &Path) {
        if self.root != root {
            *self = Self {
                root: root.to_path_buf(),
                ..Self::default()
            };
        }
        if self.scan.is_some() {
            return;
        }
        if self.catalog.is_none() {
            match Catalog::open(root, Vec::new()) {
                Ok(catalog) => self.catalog = Some(catalog),
                Err(error) => {
                    self.problem = Some(error.to_string());
                    return;
                }
            }
            self.refill();
        }
        let Some(catalog) = &self.catalog else {
            return;
        };
        let (scan, ctx) = (catalog.scan(), ctx.clone());
        let (send, receive) = channel();
        self.scan = Some(receive);
        std::thread::spawn(move || {
            // Nobody listens any more if another project was opened.
            let _ = send.send(scan.run().map_err(|error| error.to_string()));
            ctx.request_repaint();
        });
    }

    pub fn update(&mut self) {
        let Some(scan) = &self.scan else {
            return;
        };
        let found = match scan.try_recv() {
            Ok(found) => found,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("the search for files stopped".to_owned()),
        };
        self.scan = None;
        let Some(catalog) = &mut self.catalog else {
            return;
        };
        match found.and_then(|found| catalog.apply(found).map_err(|e| e.to_string())) {
            Ok(changes) => {
                self.problem = None;
                if !changes.is_empty() {
                    self.refill();
                }
            }
            Err(problem) => self.problem = Some(problem),
        }
    }

    pub fn scanning(&self) -> bool {
        self.scan.is_some()
    }

    fn refill(&mut self) {
        let Some(catalog) = &self.catalog else {
            return;
        };
        let paths = || catalog.entries().iter().map(|entry| entry.path.as_str());
        let mut by_kind: BTreeMap<AssetKind, Vec<String>> = BTreeMap::new();
        for path in paths() {
            if let Some(kind) = kind_of(path) {
                by_kind.entry(kind).or_default().push(path.to_owned());
            }
        }
        self.by_kind = by_kind;
        let fits =
            |path: &&str| self.filter.is_empty() || fuzzy_match(&self.filter, path).is_some();
        self.shown.rebuild(&mut paths().filter(fits));
        self.filtered.clone_from(&self.filter);
        if !self.filter.is_empty() {
            for key in self.shown.top.clone() {
                self.tree.expand_all(&self.shown, key);
            }
        }
    }

    fn entry(&self, key: u64) -> Option<&Entry> {
        let path = &self.shown.items.get(&key)?.path;
        Some(self.catalog.as_ref()?.get(path)?.as_ref())
    }

    pub fn show(&mut self, ui: &mut Ui) -> Option<Pick> {
        let _ = TextField::new("Find a file")
            .hint("Find a file")
            .icon(Icon::Search)
            .show(ui, &mut self.filter);
        if self.filter != self.filtered {
            self.refill();
        }
        let p = Palette::of(ui);
        if let Some(problem) = &self.problem {
            ui.label(RichText::new(problem).color(p.error));
        }
        let empty = match () {
            () if self.scanning() => "Looking for files…",
            () if !self.filter.is_empty() => "No file fits",
            () => "The project folder is empty",
        };
        let height = ui.available_height() - theme::size::CONTROL - theme::space::S;
        let out = Tree::new("Project files")
            .double_click_opens()
            .empty_text(empty)
            .height(height.max(theme::size::CONTROL))
            .show(ui, &mut self.tree, &self.shown);
        self.id = Some(out.response.id);
        let about = self.tree.cursor().and_then(|key| self.entry(key));
        ui.label(RichText::new(about.map(describe).unwrap_or_default()).color(p.text_weak));

        if out.response.drag_started()
            && let Some(item) = (self.tree.cursor()).and_then(|key| self.shown.items.get(&key))
            && let Some(kind) = item.kind
        {
            out.response.dnd_set_drag_payload(AssetDrag {
                kind: kind.as_str().to_owned(),
                path: item.path.clone(),
            });
        }
        if let Some(file) = DragAndDrop::payload::<AssetDrag>(ui.ctx())
            && let Some(at) = ui.ctx().pointer_latest_pos()
        {
            let front = studio_ui::egui::LayerId::new(
                studio_ui::egui::Order::Tooltip,
                Id::unique("dragged file"),
            );
            let name = split(&file.path).1;
            ui.ctx().layer_painter(front).text(
                at + studio_ui::vec2(14.0, 4.0),
                studio_ui::Align2::LEFT_TOP,
                name,
                theme::body(),
                p.text,
            );
        }

        let opened = self.shown.items.get(&out.activated?)?;
        if opened.folder {
            let key = key(&opened.path);
            self.tree.set_expanded(key, !self.tree.is_expanded(key));
            return None;
        }
        if opened.path.ends_with(LEVEL) {
            return Some(Pick::Open(self.root.join(&opened.path)));
        }
        if opened.kind.is_some_and(has_editor) {
            return Some(Pick::Edit(opened.path.clone()));
        }
        Some(Pick::Place(opened.path.clone()))
    }
}

/// One line about a file: its size and what is in it.
fn describe(entry: &Entry) -> String {
    let mut text = match entry.bytes {
        bytes @ 0..1_000 => format!("{bytes} B"),
        bytes @ 1_000..1_000_000 => format!("{:.0} kB", bytes as f64 / 1e3),
        bytes => format!("{:.1} MB", bytes as f64 / 1e6),
    };
    if let Some(problem) = &entry.problem {
        return format!("{text}, {problem}");
    }
    for (name, fact) in &entry.facts {
        text += &match fact {
            Fact::Number(number) => format!(", {name} {}", (number * 100.0).round() / 100.0),
            Fact::Text(what) => format!(", {name} {what}"),
        };
    }
    text
}
