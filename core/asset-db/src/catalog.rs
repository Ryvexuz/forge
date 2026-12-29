//! A searchable list of every file in a project: what it is, what it uses and what uses it.
//!
//! The list holds facts about files, never their contents, so a project of 100,000 files stays
//! small and quick to search. What a file holds comes from a [`Format`]. Images, sounds and glTF
//! models are built in. Anything else that refers to other files, such as a level, brings its own.
//! A file without a format is still listed, but what it refers to is not known.
//!
//! The project keeps four small files in [`FOLDER`]: people's labels, where files came from, the
//! last scan (safe to delete), and the plan of a move while it is under way. Deleted files stay there too, until
//! someone brings them back or gives them up.

mod added;
mod gltf;
mod json;
mod media;
mod moves;
mod origins;
mod removed;
mod search;

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use foundation::json::{JsonValue, parse_json, to_json_pretty};
use foundation::native::validate_relative_path;
use rkyv::{Archive, Deserialize, Serialize};
use threads::Pool;
use threads::prelude::*;

pub use added::Additions;
pub use gltf::{Gltf, json as gltf_json, relative_uri, resolve_uri};
pub use json::JsonReferences;
pub use media::{Image, Sound};
pub use moves::{Moves, NewContent, NewFile, Undo};
pub use origins::{NewVersion, Origin, plain_path};
pub use removed::Removed;
pub use search::{Query, Sort, natural_order};

use origins::{ORIGINS, Origins, modified, origins_text, outdated, read_origins};

use crate::codec::{decode_rkyv_lz4_with_limit, encode_rkyv_lz4};
use crate::store::{atomic_write_file, io_err};
use crate::watcher::classify_extension;
use crate::{AssetDbError, AssetKind};

/// Where a project keeps the catalogue's own files. Names that start with a dot are not listed.
pub const FOLDER: &str = ".broadsword";
const LABELS: &str = "labels.json";
const CACHE: &str = "catalog.cache";
/// Raised whenever a built-in format reports something new, so that old scans are not reused.
const CACHE_VERSION: u32 = 2;
const MAX_CACHE_BYTES: usize = 1024 * 1024 * 1024;

#[derive(Archive, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum Fact {
    Number(f64),
    Text(String),
}

/// What a [`Format`] found in one file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Details {
    pub facts: Vec<(String, Fact)>,
    /// Files this one needs, as project paths. They do not have to exist.
    pub uses: Vec<String>,
}

impl Details {
    pub fn number(&mut self, name: &str, value: f64) {
        self.facts.push((name.to_owned(), Fact::Number(value)));
    }

    pub fn text(&mut self, name: &str, value: impl Into<String>) {
        self.facts.push((name.to_owned(), Fact::Text(value.into())));
    }
}

/// Knows one kind of file.
pub trait Format: Send + Sync {
    /// Lowercase, without the dot.
    fn extensions(&self) -> &[&str];

    /// Reads what the file at the project path `path` holds. An error is shown beside the file.
    fn read(&self, path: &str, file: &mut File) -> Result<Details, String>;

    /// Rewrites the references in `data` after files have moved. The file itself goes from
    /// `from` to `to`, which may be equal. `files` tells what became of a project path, and
    /// `None` means that nothing happened to it. Returns `None` if nothing has to change.
    fn relink(
        &self,
        _from: &str,
        _to: &str,
        _data: &[u8],
        _files: &dyn Fn(&str) -> Option<NewFile>,
    ) -> Result<Option<Vec<u8>>, String> {
        Err("references in this kind of file cannot be changed".to_owned())
    }
}

/// One file of the project.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// Relative to the project folder, with `/` between folders.
    pub path: String,
    pub kind: AssetKind,
    pub bytes: u64,
    /// Nanoseconds since 1970.
    pub modified: u64,
    pub facts: Vec<(String, Fact)>,
    pub uses: Vec<String>,
    /// Why the file could not be read.
    pub problem: Option<String>,
    lower: String,
}

impl Entry {
    pub fn name(&self) -> &str {
        file_name(&self.path)
    }

    pub fn folder(&self) -> &str {
        folder_of(&self.path)
    }

    /// Lowercase, without the dot.
    pub fn extension(&self) -> &str {
        extension_of(&self.lower)
    }

    pub fn fact(&self, name: &str) -> Option<&Fact> {
        self.facts.iter().find(|(n, _)| n == name).map(|(_, f)| f)
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

fn extension_of(path: &str) -> &str {
    file_name(path).rsplit_once('.').map_or("", |(_, ext)| ext)
}

/// What is different after a scan. Paths are in order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    pub added: Vec<String>,
    pub changed: Vec<String>,
    pub removed: Vec<String>,
    /// Files that someone moved outside the catalogue, old path first. Labels moved with them.
    pub moved: Vec<(String, String)>,
    /// Whether folders came or went, which empty ones do without any file.
    pub folders: bool,
    /// Whether another program changed the labels, such as when a colleague's arrive.
    pub labels: bool,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// A file that something needs and that is not there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    pub path: String,
    pub used_by: Vec<String>,
    /// Files elsewhere with the same name, ignoring upper and lower case.
    pub maybe: Vec<String>,
}

/// Fast non-cryptographic hasher for internal catalogue maps/sets.
#[derive(Clone, Default)]
pub(super) struct FxBuildHasher;

pub(super) struct FxHasher(u64);

const FX_K: u64 = 0x517c_c1b7_2722_0a95;

impl BuildHasher for FxBuildHasher {
    type Hasher = FxHasher;

    #[inline]
    fn build_hasher(&self) -> Self::Hasher {
        FxHasher(0)
    }
}

impl FxHasher {
    #[inline]
    fn mix(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(FX_K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let w = u64::from_ne_bytes(bytes[..8].try_into().unwrap());
            self.mix(w);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let w = u32::from_ne_bytes(bytes[..4].try_into().unwrap());
            self.mix(u64::from(w));
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            let w = u16::from_ne_bytes(bytes[..2].try_into().unwrap());
            self.mix(u64::from(w));
            bytes = &bytes[2..];
        }
        if let Some(&b) = bytes.first() {
            self.mix(u64::from(b));
        }
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.mix(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.mix(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.mix(i as u64);
    }
}

pub(super) type FxHashMap<K, V> = HashMap<K, V, FxBuildHasher>;
pub(super) type FxHashSet<K> = HashSet<K, FxBuildHasher>;

type Formats = FxHashMap<String, Arc<dyn Format>>;
/// Of every file that has any.
type Labels = BTreeMap<String, BTreeSet<String>>;

/// What one scan found, with everything that takes time worked out already.
struct Listing {
    /// In byte order of the path.
    entries: Vec<Arc<Entry>>,
    /// Which entries use a path, whether that path exists or not.
    users: FxHashMap<String, Vec<u32>>,
    /// Bitset over `entries`: bit `i` is set iff at least one entry uses `entries[i].path`.
    used_bits: Vec<u64>,
    /// Needed files that are not there, in order.
    missing: Vec<String>,
    /// Byte offset where `file_name(&e.lower)` starts inside `e.lower`.
    name_starts: Vec<u32>,
    /// Entry indices in natural name order and natural path order.
    by_name: Vec<u32>,
    by_path: Vec<u32>,
    /// The place of every entry when sorted by name and by path.
    name_ranks: Vec<u32>,
    path_ranks: Vec<u32>,
    /// Every folder, empty ones too, in byte order of the path.
    folders: Vec<String>,
}

impl Listing {
    #[inline]
    fn is_used(&self, index: usize) -> bool {
        (self.used_bits[index >> 6] >> (index & 63)) & 1 != 0
    }

    #[inline]
    fn lower_name(&self, index: usize) -> &str {
        &self.entries[index].lower[self.name_starts[index] as usize..]
    }

    fn new(entries: Vec<Arc<Entry>>, folders: Vec<String>) -> Self {
        let n = entries.len();
        let mut users: FxHashMap<String, Vec<u32>> = FxHashMap::default();
        let mut name_starts = Vec::with_capacity(n);
        for (i, entry) in entries.iter().enumerate() {
            let start = entry.lower.rfind('/').map_or(0, |pos| pos + 1);
            name_starts.push(start as u32);
            for used in &entry.uses {
                match users.get_mut(used) {
                    Some(list) => list.push(i as u32),
                    None => {
                        users.insert(used.clone(), vec![i as u32]);
                    }
                }
            }
        }
        let mut used_bits = vec![0_u64; n.div_ceil(64)];
        let mut missing = Vec::new();
        for p in users.keys() {
            match entries.binary_search_by(|e| e.path.cmp(p)) {
                Ok(idx) => used_bits[idx >> 6] |= 1_u64 << (idx & 63),
                Err(_) => missing.push(p.clone()),
            }
        }
        missing.sort_unstable();

        let (by_name, name_ranks, by_path, path_ranks) = if n <= 1 {
            let ids: Vec<u32> = (0..n as u32).collect();
            (ids.clone(), ids.clone(), ids.clone(), ids)
        } else {
            let mut by_name: Vec<u32> = (0..n as u32).collect();
            let mut by_path: Vec<u32> = (0..n as u32).collect();
            Pool::shared().run(|| {
                by_name.par_sort_unstable_by(|&a, &b| {
                    let na = &entries[a as usize].lower[name_starts[a as usize] as usize..];
                    let nb = &entries[b as usize].lower[name_starts[b as usize] as usize..];
                    search::natural_order_lower(na, nb).then_with(|| a.cmp(&b))
                });
                by_path.par_sort_unstable_by(|&a, &b| {
                    search::natural_order_lower(&entries[a as usize].lower, &entries[b as usize].lower)
                        .then_with(|| a.cmp(&b))
                });
            });
            let mut name_ranks = vec![0_u32; n];
            for (rank, &i) in by_name.iter().enumerate() {
                name_ranks[i as usize] = rank as u32;
            }
            let mut path_ranks = vec![0_u32; n];
            for (rank, &i) in by_path.iter().enumerate() {
                path_ranks[i as usize] = rank as u32;
            }
            (by_name, name_ranks, by_path, path_ranks)
        };
        Self {
            entries,
            users,
            used_bits,
            missing,
            name_starts,
            by_name,
            by_path,
            name_ranks,
            path_ranks,
            folders,
        }
    }
}

/// The part of a list in byte order that is below `folder`.
fn below<'a, T>(list: &'a [T], folder: &str, path: impl Fn(&T) -> &str) -> &'a [T] {
    if folder.is_empty() {
        return list;
    }
    let prefix = format!("{folder}/");
    let start = list.partition_point(|item| *path(item) < *prefix);
    let len = list[start..].partition_point(|item| path(item).starts_with(&prefix));
    &list[start..start + len]
}

/// The list for one project folder.
#[derive(Clone)]
pub struct Catalog {
    root: PathBuf,
    formats: Arc<Formats>,
    listing: Arc<Listing>,
    labels: Arc<Labels>,
    origins: Arc<Origins>,
    outdated: Arc<Vec<String>>,
    /// Files and folders the last scan could not list, with the reason.
    skipped: Vec<(String, String)>,
}

impl Catalog {
    /// Opens the project folder `root` with what the last scan found. Call [`Self::refresh`], or
    /// run a [`Scan`] on another thread, to find out what has changed since.
    pub fn open(root: &Path, extra: Vec<Arc<dyn Format>>) -> Result<Self, AssetDbError> {
        if !root.is_dir() {
            return Err(AssetDbError::NotFound(format!(
                "project folder {}",
                root.display()
            )));
        }
        let mut formats = Formats::default();
        let built_in: [Arc<dyn Format>; 3] = [Arc::new(Image), Arc::new(Sound), Arc::new(Gltf)];
        for format in built_in.into_iter().chain(extra) {
            for extension in format.extensions() {
                formats.insert((*extension).to_owned(), format.clone());
            }
        }
        moves::recover(root)?;
        let mut catalog = Self {
            root: root.to_path_buf(),
            formats: Arc::new(formats),
            listing: Arc::new(Listing::new(Vec::new(), Vec::new())),
            labels: Arc::new(read_labels(&root.join(FOLDER).join(LABELS))?),
            origins: Arc::new(read_origins(root)?),
            outdated: Arc::default(),
            skipped: Vec::new(),
        };
        // A missing, damaged or outdated scan only costs the time of a new one.
        if let Some((entries, folders)) = catalog.read_cache() {
            catalog.listing = Arc::new(Listing::new(entries, folders));
        }
        Ok(catalog)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Every file, in byte order of the path.
    pub fn entries(&self) -> &[Arc<Entry>] {
        &self.listing.entries
    }

    pub fn get(&self, path: &str) -> Option<&Arc<Entry>> {
        self.index(path).map(|i| &self.listing.entries[i])
    }

    fn index(&self, path: &str) -> Option<usize> {
        self.listing
            .entries
            .binary_search_by(|e| e.path.as_str().cmp(path))
            .ok()
    }

    pub fn skipped(&self) -> &[(String, String)] {
        &self.skipped
    }

    /// The folders and files directly in `folder`, where `""` is the project folder.
    pub fn list(&self, folder: &str) -> (Vec<String>, Vec<Arc<Entry>>) {
        let start = if folder.is_empty() {
            0
        } else {
            folder.len() + 1
        };
        let direct = |path: &str| !path[start..].contains('/');
        let mut folders: Vec<String> = (self.folders_inside(folder).iter())
            .filter(|path| direct(path))
            .cloned()
            .collect();
        let mut files: Vec<Arc<Entry>> = (self.inside(folder).iter())
            .filter(|entry| direct(&entry.path))
            .cloned()
            .collect();
        folders.sort_by(|a, b| natural_order(a, b));
        files.sort_by(|a, b| natural_order(&a.path, &b.path));
        (folders, files)
    }

    /// Every file below `folder`.
    pub fn inside(&self, folder: &str) -> &[Arc<Entry>] {
        below(&self.listing.entries, folder, |entry| &entry.path)
    }

    /// Every folder below `folder`, in byte order.
    pub fn folders_inside(&self, folder: &str) -> &[String] {
        below(&self.listing.folders, folder, |path| path)
    }

    /// Whether this is a folder of the project. `""` is the project folder.
    pub fn has_folder(&self, path: &str) -> bool {
        let folders = &self.listing.folders;
        path.is_empty() || folders.binary_search_by(|f| f.as_str().cmp(path)).is_ok()
    }

    /// What `path` needs directly.
    pub fn uses(&self, path: &str) -> &[String] {
        self.get(path).map_or(&[], |e| &e.uses)
    }

    /// What needs `path` directly. `path` does not have to exist.
    pub fn used_by(&self, path: &str) -> Vec<&Arc<Entry>> {
        self.listing
            .users
            .get(path)
            .into_iter()
            .flatten()
            .map(|&i| &self.listing.entries[i as usize])
            .collect()
    }

    /// Everything that needs any of `paths`, directly or through something else.
    pub fn everything_using(&self, paths: &[&str]) -> Vec<&Arc<Entry>> {
        self.everything_using_indices(paths)
            .into_iter()
            .map(|i| &self.listing.entries[i as usize])
            .collect()
    }

    pub(super) fn everything_using_indices(&self, paths: &[&str]) -> Vec<u32> {
        let mut found: FxHashSet<u32> = FxHashSet::default();
        let mut queue: VecDeque<&str> = paths.iter().copied().collect();
        while let Some(path) = queue.pop_front() {
            for &user in self.listing.users.get(path).into_iter().flatten() {
                if found.insert(user) {
                    queue.push_back(&self.listing.entries[user as usize].path);
                }
            }
        }
        let mut out: Vec<u32> = found.into_iter().collect();
        out.sort_unstable();
        out
    }

    /// Everything `paths` need, directly or through something else, as far as it exists.
    pub fn everything_used_by(&self, paths: &[&str]) -> Vec<&Arc<Entry>> {
        self.everything_used_by_indices(paths)
            .into_iter()
            .map(|i| &self.listing.entries[i as usize])
            .collect()
    }

    pub(super) fn everything_used_by_indices(&self, paths: &[&str]) -> Vec<u32> {
        let mut found: FxHashSet<u32> = FxHashSet::default();
        let mut queue: VecDeque<&str> = paths.iter().copied().collect();
        while let Some(path) = queue.pop_front() {
            for used in self.uses(path) {
                if let Some(i) = self.index(used)
                    && found.insert(i as u32)
                {
                    queue.push_back(used);
                }
            }
        }
        let mut out: Vec<u32> = found.into_iter().collect();
        out.sort_unstable();
        out
    }

    /// Needed files that are not there.
    pub fn missing(&self) -> Vec<Missing> {
        if self.listing.missing.is_empty() {
            return Vec::new();
        }
        let mut by_name: HashMap<&str, Vec<&str>> = HashMap::new();
        for entry in &self.listing.entries {
            by_name
                .entry(file_name(&entry.lower))
                .or_default()
                .push(&entry.path);
        }
        self.listing
            .missing
            .iter()
            .map(|path| Missing {
                used_by: self
                    .used_by(path)
                    .into_iter()
                    .map(|e| e.path.clone())
                    .collect(),
                maybe: by_name
                    .get(file_name(&path.to_lowercase()))
                    .into_iter()
                    .flatten()
                    .map(|&p| p.to_owned())
                    .collect(),
                path: path.clone(),
            })
            .collect()
    }

    #[inline]
    fn is_unused_index(&self, index: usize, entry: &Entry) -> bool {
        // Scenes are what everything else is for, and nobody knows what a generic file is for.
        !matches!(entry.kind, AssetKind::Scene | AssetKind::Generic)
            && !self.listing.is_used(index)
    }

    /// Labels in use, with the number of files.
    pub fn labels(&self) -> BTreeMap<&str, usize> {
        let mut counts = BTreeMap::new();
        for label in self.labels.values().flatten() {
            *counts.entry(label.as_str()).or_default() += 1;
        }
        counts
    }

    pub fn labels_of(&self, path: &str) -> impl Iterator<Item = &str> {
        self.labels
            .get(path)
            .into_iter()
            .flatten()
            .map(|l| l.as_str())
    }

    /// Adds or removes one label on several files and saves. Returns the files that changed, which
    /// is what undoing it needs.
    pub fn set_label(
        &mut self,
        paths: &[&str],
        label: &str,
        on: bool,
    ) -> Result<Vec<String>, AssetDbError> {
        let label = label.trim();
        if label.is_empty() || label.len() > 64 || label.contains(|c: char| c.is_control()) {
            return Err(AssetDbError::Refused(
                "a label has 1 to 64 letters, digits, spaces or signs".to_owned(),
            ));
        }
        let mut labels = Labels::clone(&self.labels);
        let mut changed = Vec::new();
        for &path in paths {
            if self.index(path).is_none() {
                return Err(AssetDbError::NotFound(path.to_owned()));
            }
            let of_path = labels.entry(path.to_owned()).or_default();
            let different = if on {
                of_path.insert(label.to_owned())
            } else {
                of_path.remove(label)
            };
            if different {
                changed.push(path.to_owned());
            }
        }
        labels.retain(|_, l| !l.is_empty());
        if !changed.is_empty() {
            self.save_labels(labels)?;
        }
        Ok(changed)
    }

    /// Writes a small file of a program into the catalogue's own folder, all of it or nothing.
    pub fn keep(&self, name: &str, bytes: &[u8]) -> Result<(), AssetDbError> {
        atomic_write_file(&own_folder(&self.root)?.join(name), bytes)
    }

    fn save_labels(&mut self, labels: Labels) -> Result<(), AssetDbError> {
        if labels != *self.labels {
            let text = labels_text(&labels)?;
            atomic_write_file(&own_folder(&self.root)?.join(LABELS), text.as_bytes())?;
            self.labels = Arc::new(labels);
        }
        Ok(())
    }

    fn save_origins(&mut self, origins: Origins) -> Result<(), AssetDbError> {
        if origins != *self.origins {
            let text = origins_text(&self.root, &origins)?;
            atomic_write_file(&own_folder(&self.root)?.join(ORIGINS), text.as_bytes())?;
            self.origins = Arc::new(origins);
        }
        Ok(())
    }

    /// Prepares a scan that can run on another thread while this catalogue stays in use.
    pub fn scan(&self) -> Scan {
        Scan {
            root: self.root.clone(),
            formats: self.formats.clone(),
            known: self.listing.clone(),
            labels: self.labels.clone(),
            origins: self.origins.clone(),
            outdated: self.outdated.clone(),
        }
    }

    /// Takes over what a scan found.
    pub fn apply(&mut self, found: Found) -> Result<Changes, AssetDbError> {
        let mut changes = Changes::default();
        self.skipped = found.skipped;
        if let Some(labels) = found.labels {
            self.labels = Arc::new(labels);
            changes.labels = true;
        }
        if let Some(origins) = found.origins {
            self.origins = Arc::new(origins);
        }
        self.outdated = found.outdated;
        if Arc::ptr_eq(&self.listing, &found.listing) {
            return Ok(changes);
        }
        changes.folders = self.listing.folders != found.listing.folders;
        let (old, new) = (&self.listing.entries, &found.listing.entries);
        merge(old, new, |old, new| match (old, new) {
            (Some(old), Some(new)) if old != new => changes.changed.push(new.path.clone()),
            (Some(old), None) => changes.removed.push(old.path.clone()),
            (None, Some(new)) => changes.added.push(new.path.clone()),
            _ => {}
        });
        follow_moves(old, new, &mut changes);
        if !changes.moved.is_empty() {
            let mut labels = Labels::clone(&self.labels);
            for (from, to) in &changes.moved {
                if let Some(old) = labels.remove(from) {
                    labels.entry(to.clone()).or_default().extend(old);
                }
            }
            self.save_labels(labels)?;
            let mut origins = Origins::clone(&self.origins);
            follow(&mut origins, &changes.moved);
            self.save_origins(origins)?;
        }
        self.listing = found.listing;
        Ok(changes)
    }

    /// Scans and applies in one go.
    pub fn refresh(&mut self) -> Result<Changes, AssetDbError> {
        let found = self.scan().run()?;
        self.apply(found)
    }

    fn read_cache(&self) -> Option<(Vec<Arc<Entry>>, Vec<String>)> {
        let bytes = fs::read(self.root.join(FOLDER).join(CACHE)).ok()?;
        let cache = decode_rkyv_lz4_with_limit::<Cache>(&bytes, MAX_CACHE_BYTES)
            .and_then(|archive| archive.deserialize())
            .ok()?;
        let sorted = cache.files.windows(2).all(|two| two[0].path < two[1].path)
            && cache.folders.windows(2).all(|two| two[0] < two[1]);
        if cache.version != CACHE_VERSION || cache.formats != format_names(&self.formats) || !sorted
        {
            return None;
        }
        let files = cache.files.into_iter().map(|file| {
            let mut entry = new_entry(file.path, file.bytes, file.modified);
            entry.facts = file.facts;
            entry.uses = file.uses;
            entry.problem = file.problem;
            Arc::new(entry)
        });
        Some((files.collect(), cache.folders))
    }
}

/// Takes along what is known about files with a new path.
fn follow<T>(known: &mut BTreeMap<String, T>, moved: &[(String, String)]) {
    // All of them first, because two files can trade names.
    let taken: Vec<(String, T)> = moved
        .iter()
        .filter_map(|(from, to)| Some((to.clone(), known.remove(from)?)))
        .collect();
    known.extend(taken);
}

/// A file that vanished and one that appeared with the same size, time and extension are the
/// same file, as long as there is only one of each.
fn follow_moves(old: &[Arc<Entry>], new: &[Arc<Entry>], changes: &mut Changes) {
    type Same<'a> = (u64, u64, &'a str);
    fn single<'a>(
        entries: &'a [Arc<Entry>],
        paths: &'a [String],
    ) -> HashMap<Same<'a>, Option<&'a str>> {
        let mut found = HashMap::new();
        for path in paths {
            let Ok(i) = entries.binary_search_by(|e| e.path.cmp(path)) else {
                continue;
            };
            let entry = &entries[i];
            found
                .entry((entry.bytes, entry.modified, entry.extension()))
                .and_modify(|only| *only = None)
                .or_insert(Some(path.as_str()));
        }
        found
    }
    let gone = single(old, &changes.removed);
    let appeared = single(new, &changes.added);
    let mut moved: Vec<(String, String)> = gone
        .iter()
        .filter_map(|(same, from)| {
            let to = appeared.get(same).copied().flatten()?;
            Some(((*from)?.to_owned(), to.to_owned()))
        })
        .collect();
    moved.sort_unstable();
    let from: HashSet<&String> = moved.iter().map(|(from, _)| from).collect();
    let to: HashSet<&String> = moved.iter().map(|(_, to)| to).collect();
    changes.removed.retain(|path| !from.contains(path));
    changes.added.retain(|path| !to.contains(path));
    changes.moved = moved;
}

fn write_cache(
    root: &Path,
    formats: &Formats,
    entries: &[Arc<Entry>],
    folders: &[String],
) -> Result<(), AssetDbError> {
    let cache = Cache {
        folders: folders.to_vec(),
        version: CACHE_VERSION,
        formats: format_names(formats),
        files: entries
            .iter()
            .map(|e| CachedFile {
                path: e.path.clone(),
                bytes: e.bytes,
                modified: e.modified,
                facts: e.facts.clone(),
                uses: e.uses.clone(),
                problem: e.problem.clone(),
            })
            .collect(),
    };
    let bytes = encode_rkyv_lz4(&cache)?;
    atomic_write_file(&own_folder(root)?.join(CACHE), &bytes)
}

fn format_names(formats: &Formats) -> Vec<String> {
    let mut names: Vec<_> = formats.keys().cloned().collect();
    names.sort_unstable();
    names
}

fn new_entry(path: String, bytes: u64, modified: u64) -> Entry {
    let lower = if path.is_ascii() {
        path.to_ascii_lowercase()
    } else {
        path.to_lowercase()
    };
    Entry {
        kind: classify_extension(extension_of(&lower)),
        path,
        bytes,
        modified,
        facts: Vec::new(),
        uses: Vec::new(),
        problem: None,
        lower,
    }
}

/// Walks two lists in path order side by side.
fn merge(
    old: &[Arc<Entry>],
    new: &[Arc<Entry>],
    mut each: impl FnMut(Option<&Arc<Entry>>, Option<&Arc<Entry>>),
) {
    let (mut old, mut new) = (old.iter().peekable(), new.iter().peekable());
    loop {
        let order = match (old.peek(), new.peek()) {
            (None, None) => return,
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(a), Some(b)) => a.path.cmp(&b.path),
        };
        match order {
            Ordering::Less => each(old.next(), None),
            Ordering::Greater => each(None, new.next()),
            Ordering::Equal => each(old.next(), new.next()),
        }
    }
}

#[derive(Archive, Serialize, Deserialize)]
struct Cache {
    version: u32,
    formats: Vec<String>,
    files: Vec<CachedFile>,
    folders: Vec<String>,
}

#[derive(Archive, Serialize, Deserialize)]
struct CachedFile {
    path: String,
    bytes: u64,
    modified: u64,
    facts: Vec<(String, Fact)>,
    uses: Vec<String>,
    problem: Option<String>,
}

fn own_folder(root: &Path) -> Result<PathBuf, AssetDbError> {
    let folder = root.join(FOLDER);
    fs::create_dir_all(&folder).map_err(|e| io_err(&folder, e))?;
    Ok(folder)
}

/// Labels are people's work, so a damaged file is an error and not an empty list.
fn read_labels(path: &Path) -> Result<Labels, AssetDbError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Labels::new()),
        Err(e) => return Err(io_err(path, e)),
    };
    let bad = || AssetDbError::CorruptStore(format!("{} is not a list of labels", path.display()));
    let json = parse_json(&text).map_err(|_| bad())?;
    let mut labels = Labels::new();
    for (file, list) in json.as_object().ok_or_else(bad)? {
        let mut of_file = BTreeSet::new();
        for label in list.as_array().ok_or_else(bad)? {
            of_file.insert(label.as_str().ok_or_else(bad)?.to_owned());
        }
        labels.insert(file.clone(), of_file);
    }
    Ok(labels)
}

fn labels_text(labels: &Labels) -> Result<String, AssetDbError> {
    let text = |s: &String| JsonValue::String(s.clone());
    let json = JsonValue::Object(
        labels
            .iter()
            .map(|(path, l)| (path.clone(), JsonValue::Array(l.iter().map(text).collect())))
            .collect(),
    );
    let mut out = to_json_pretty(&json).map_err(|e| AssetDbError::CorruptStore(e.to_string()))?;
    out.push('\n');
    Ok(out)
}

/// Accepts only paths that mean the same file on Linux, Windows and macOS.
pub fn check_path(path: &str) -> Result<(), String> {
    let clean = validate_relative_path("project", path).map_err(|e| e.to_string())?;
    let parts: Vec<_> = clean.iter().filter_map(|part| part.to_str()).collect();
    if parts.join("/") != path {
        return Err(format!(
            "path `{path}` must be written `{}`",
            parts.join("/")
        ));
    }
    if path.len() > 200 {
        return Err(format!("path `{path}` is longer than 200 bytes"));
    }
    for part in parts {
        if part.contains(['<', '>', ':', '"', '|', '?', '*']) || part.contains(char::is_control) {
            return Err(format!(
                "path `{path}` has a character Windows does not allow"
            ));
        }
        if part.ends_with(['.', ' ']) || part.starts_with(' ') {
            return Err(format!(
                "path `{path}` has a name that starts or ends with a space or dot"
            ));
        }
        let stem = part.split('.').next().unwrap_or(part).to_ascii_lowercase();
        let numbered = ["com", "lpt"].iter().any(|device| {
            stem.strip_prefix(device)
                .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
        });
        if numbered || matches!(stem.as_str(), "con" | "prn" | "aux" | "nul") {
            return Err(format!(
                "path `{path}` uses the reserved Windows name `{part}`"
            ));
        }
    }
    Ok(())
}

/// Finds out what is in the project folder and saves that for the next start. Reads only files
/// whose size or time has changed.
pub struct Scan {
    root: PathBuf,
    formats: Arc<Formats>,
    known: Arc<Listing>,
    labels: Arc<Labels>,
    origins: Arc<Origins>,
    outdated: Arc<Vec<String>>,
}

/// What a [`Scan`] found, for [`Catalog::apply`].
pub struct Found {
    listing: Arc<Listing>,
    skipped: Vec<(String, String)>,
    /// If they are not the known ones.
    labels: Option<Labels>,
    /// The same.
    origins: Option<Origins>,
    outdated: Arc<Vec<String>>,
    /// How many files had to be opened.
    pub read: usize,
    /// Whether anything is different from what was known.
    pub changed: bool,
}

/// What is in the project folder.
#[derive(Default)]
struct Walked {
    files: Vec<Entry>,
    folders: Vec<String>,
    skipped: Vec<(String, String)>,
}

impl Scan {
    pub fn run(self) -> Result<Found, AssetDbError> {
        let walked = self.walk_root()?;
        let Walked {
            mut files,
            mut folders,
            mut skipped,
        } = walked;
        if files.len() >= 1024 {
            Pool::shared().run(|| {
                files.par_sort_unstable_by(|a, b| a.path.cmp(&b.path));
                folders.par_sort_unstable();
            });
        } else {
            files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
            folders.sort_unstable();
        }

        let mut entries: Vec<Option<Arc<Entry>>> = Vec::with_capacity(files.len());
        let mut to_read = Vec::new();
        let known = &self.known.entries;
        let mut ki = 0_usize;
        for file in files {
            while ki < known.len() && known[ki].path < file.path {
                ki += 1;
            }
            let same = (ki < known.len() && known[ki].path == file.path)
                .then(|| &known[ki])
                .filter(|e| e.bytes == file.bytes && e.modified == file.modified);
            if same.is_none() {
                to_read.push((entries.len(), Mutex::new(Some(file))));
            }
            entries.push(same.cloned());
        }

        let read = |(_, slot): &(usize, Mutex<Option<Entry>>)| {
            let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = slot.as_mut() {
                self.read(entry);
            }
        };
        if to_read.len() < 32 {
            to_read.iter().for_each(read);
        } else {
            // A panic is a bug in one format. It must not take the whole list down with it.
            let _ = Pool::beside().parallel_for(to_read.len(), |i| read(&to_read[i]));
        }
        let count = to_read.len();
        for (i, slot) in to_read {
            entries[i] = slot
                .into_inner()
                .unwrap_or_else(PoisonError::into_inner)
                .map(Arc::new);
        }
        let entries: Vec<_> = entries.into_iter().flatten().collect();
        let listed = entries != self.known.entries || folders != self.known.folders;
        let listing = if listed {
            // Without it the next start only takes longer, as in a folder nobody may write to.
            let _ = write_cache(&self.root, &self.formats, &entries, &folders);
            Arc::new(Listing::new(entries, folders))
        } else {
            self.known
        };
        // Damaged ones stay as they were known, and the next label saves them whole again.
        let labels = match read_labels(&self.root.join(FOLDER).join(LABELS)) {
            Ok(labels) => Some(labels).filter(|labels| *labels != *self.labels),
            Err(e) => {
                skipped.push((format!("{FOLDER}/{LABELS}"), e.to_string()));
                None
            }
        };
        let origins = match read_origins(&self.root) {
            Ok(origins) => Some(origins).filter(|origins| *origins != *self.origins),
            Err(e) => {
                skipped.push((format!("{FOLDER}/{ORIGINS}"), e.to_string()));
                None
            }
        };
        let there = listing.entries.iter().map(|entry| entry.path.as_str());
        let outdated = outdated(origins.as_ref().unwrap_or(&self.origins), there);
        let aged = outdated != *self.outdated;
        Ok(Found {
            listing,
            skipped,
            changed: listed || labels.is_some() || origins.is_some() || aged,
            labels,
            origins,
            outdated: if aged {
                Arc::new(outdated)
            } else {
                self.outdated
            },
            read: count,
        })
    }

    fn read(&self, entry: &mut Entry) {
        let Some(format) = self.formats.get(extension_of(&entry.lower)) else {
            return;
        };
        // Stays if the format panics.
        entry.problem = Some("the file could not be understood".to_owned());
        let details = File::open(self.root.join(&entry.path))
            .map_err(|e| e.to_string())
            .and_then(|mut file| format.read(&entry.path, &mut file));
        match details {
            Ok(mut details) => {
                details.uses.sort_unstable();
                details.uses.dedup();
                entry.facts = details.facts;
                entry.uses = details.uses;
                entry.problem = None;
            }
            Err(problem) => entry.problem = Some(problem),
        }
    }

    fn walk_root(&self) -> Result<Walked, AssetDbError> {
        let mut root_out = Walked::default();
        let mut subdirs: Vec<(PathBuf, String)> = Vec::new();
        self.collect_dir(&self.root, "", &mut root_out, &mut subdirs)?;

        // Fan out one level deeper when the root only has a handful of directories,
        // e.g. `folder_0/set_0..set_N`, so parallel workers stay balanced.
        let mut work: Vec<(PathBuf, String)> = Vec::new();
        if subdirs.len() < 8 {
            for (path, shown) in subdirs {
                let prefix = format!("{shown}/");
                if let Err(e) = self.collect_dir(&path, &prefix, &mut root_out, &mut work) {
                    root_out.skipped.push((shown.clone(), e.to_string()));
                }
                root_out.folders.push(shown);
            }
        } else {
            work = subdirs;
        }

        if work.len() < 2 {
            for (path, shown) in work {
                if let Err(e) = self.walk(&path, &format!("{shown}/"), &mut root_out) {
                    root_out.skipped.push((shown.clone(), e.to_string()));
                }
                root_out.folders.push(shown);
            }
            return Ok(root_out);
        }

        let slots: Vec<Mutex<Walked>> = (0..work.len()).map(|_| Mutex::new(Walked::default())).collect();
        let _ = Pool::beside().parallel_for(work.len(), |i| {
            let (ref path, ref shown) = work[i];
            let mut local = Walked::default();
            if let Err(e) = self.walk(path, &format!("{shown}/"), &mut local) {
                local.skipped.push((shown.clone(), e.to_string()));
            }
            local.folders.push(shown.clone());
            *slots[i].lock().unwrap_or_else(PoisonError::into_inner) = local;
        });

        let mut total_files = root_out.files.len();
        let mut total_folders = root_out.folders.len();
        let parts: Vec<Walked> = slots
            .into_iter()
            .map(|m| {
                let w = m.into_inner().unwrap_or_else(PoisonError::into_inner);
                total_files += w.files.len();
                total_folders += w.folders.len();
                w
            })
            .collect();
        root_out.files.reserve(total_files - root_out.files.len());
        root_out.folders.reserve(total_folders - root_out.folders.len());
        for mut part in parts {
            root_out.files.append(&mut part.files);
            root_out.folders.append(&mut part.folders);
            root_out.skipped.append(&mut part.skipped);
        }
        Ok(root_out)
    }

    fn collect_dir(
        &self,
        dir: &Path,
        prefix: &str,
        out: &mut Walked,
        subdirs: &mut Vec<(PathBuf, String)>,
    ) -> Result<(), AssetDbError> {
        for item in fs::read_dir(dir).map_err(|e| io_err(dir, e))? {
            let item = item.map_err(|e| io_err(dir, e))?;
            let name = item.file_name();
            let Some(name_str) = name.to_str() else {
                let shown = format!("{prefix}{}", name.to_string_lossy());
                out.skipped
                    .push((shown, "the name is not valid Unicode".to_owned()));
                continue;
            };
            if name_str.starts_with('.') {
                continue;
            }
            let mut shown = String::with_capacity(prefix.len() + name_str.len());
            shown.push_str(prefix);
            shown.push_str(name_str);
            // Does not follow links, which could lead out of the project or in circles.
            let meta = match item.metadata() {
                Ok(meta) => meta,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    out.skipped.push((shown, e.to_string()));
                    continue;
                }
            };
            if meta.is_dir() {
                subdirs.push((item.path(), shown));
            } else if meta.is_file() {
                out.files
                    .push(new_entry(shown, meta.len(), modified(&meta)));
            } else {
                out.skipped
                    .push((shown, "links and devices are not listed".to_owned()));
            }
        }
        Ok(())
    }

    fn walk(&self, dir: &Path, prefix: &str, out: &mut Walked) -> Result<(), AssetDbError> {
        for item in fs::read_dir(dir).map_err(|e| io_err(dir, e))? {
            let item = item.map_err(|e| io_err(dir, e))?;
            let name = item.file_name();
            let Some(name_str) = name.to_str() else {
                let shown = format!("{prefix}{}", name.to_string_lossy());
                out.skipped
                    .push((shown, "the name is not valid Unicode".to_owned()));
                continue;
            };
            if name_str.starts_with('.') {
                continue;
            }
            let mut shown = String::with_capacity(prefix.len() + name_str.len());
            shown.push_str(prefix);
            shown.push_str(name_str);
            // Does not follow links, which could lead out of the project or in circles.
            let meta = match item.metadata() {
                Ok(meta) => meta,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    out.skipped.push((shown, e.to_string()));
                    continue;
                }
            };
            if meta.is_dir() {
                let mut child_prefix = String::with_capacity(shown.len() + 1);
                child_prefix.push_str(&shown);
                child_prefix.push('/');
                if let Err(e) = self.walk(&item.path(), &child_prefix, out) {
                    out.skipped.push((shown.clone(), e.to_string()));
                }
                out.folders.push(shown);
            } else if meta.is_file() {
                out.files
                    .push(new_entry(shown, meta.len(), modified(&meta)));
            } else {
                out.skipped
                    .push((shown, "links and devices are not listed".to_owned()));
            }
        }
        Ok(())
    }
}
