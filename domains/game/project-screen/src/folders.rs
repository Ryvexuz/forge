//! The folders of the project as a tree.

use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use asset_db::catalog::{Catalog, natural_order};
use studio_ui::Icon;
use studio_ui::controls::tree::TreeSource;

use crate::{folder_of, name_of};

/// The same for a path as long as the program runs.
pub fn key(path: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    hasher.finish()
}

/// Where a folder is now that is not there any more. A file that was in it tells.
pub fn new_place(catalog: &Catalog, folder: &str, moved: &[(String, String)]) -> Option<String> {
    if catalog.has_folder(folder) {
        return None;
    }
    let start = format!("{folder}/");
    moved.iter().find_map(|(from, to)| {
        let rest = from.strip_prefix(&start)?;
        let new = to.strip_suffix(rest)?.strip_suffix('/')?;
        catalog.has_folder(new).then(|| new.to_owned())
    })
}

struct Folder {
    path: String,
    parent: Option<u64>,
    children: Vec<u64>,
}

/// The project folder at the top, and everything below it.
pub struct Folders {
    revision: u64,
    /// The name of the project folder.
    top: String,
    items: HashMap<u64, Folder>,
}

impl Folders {
    /// `paths` in byte order, so that every folder comes after the one it is in.
    pub fn new(revision: u64, top: String, paths: &[String]) -> Self {
        let mut items = HashMap::with_capacity(paths.len() + 1);
        let folder = |path: &str, parent| Folder {
            path: path.to_owned(),
            parent,
            children: Vec::new(),
        };
        items.insert(key(""), folder("", None));
        let mut sorted: Vec<&String> = paths.iter().collect();
        sorted.sort_by(|a, b| natural_order(a, b));
        for path in &sorted {
            items.insert(key(path), folder(path, Some(key(folder_of(path)))));
        }
        for path in sorted {
            if let Some(above) = items.get_mut(&key(folder_of(path))) {
                above.children.push(key(path));
            }
        }
        Self {
            revision,
            top,
            items,
        }
    }

    pub fn path(&self, key: u64) -> Option<&str> {
        self.items.get(&key).map(|folder| folder.path.as_str())
    }
}

impl TreeSource for Folders {
    type Key = u64;

    fn revision(&self) -> u64 {
        self.revision
    }
    fn children(&self, parent: Option<u64>, out: &mut Vec<u64>) {
        match parent {
            None => out.push(key("")),
            Some(parent) => out.extend(self.items.get(&parent).iter().flat_map(|f| &f.children)),
        }
    }
    fn has_children(&self, key: u64) -> bool {
        (self.items.get(&key)).is_some_and(|folder| !folder.children.is_empty())
    }
    fn parent(&self, key: u64) -> Option<u64> {
        self.items.get(&key)?.parent
    }
    fn contains(&self, key: u64) -> bool {
        self.items.contains_key(&key)
    }
    fn label(&self, key: u64) -> Cow<'_, str> {
        match self.path(key) {
            Some("") => self.top.as_str().into(),
            path => name_of(path.unwrap_or_default()).into(),
        }
    }
    fn icon(&self, _: u64) -> Option<Icon> {
        Some(Icon::Folder)
    }
    // Nothing may happen to the project folder itself.
    fn can_rename(&self, it: u64) -> bool {
        it != key("")
    }
    fn can_move(&self, it: u64) -> bool {
        it != key("")
    }
    fn can_delete(&self, it: u64) -> bool {
        it != key("")
    }
    fn accepts(&self, parent: Option<u64>, _: &[u64]) -> bool {
        parent.is_some()
    }
}
