//! Where files from elsewhere came from, and which of them have changed there since.
//!
//! A model that is made in another program lives on outside of the project. The list remembers it,
//! so that a new version can take the place of the old one, under the same name and for
//! everything that uses it.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, Metadata};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use foundation::json::{JsonValue, parse_json, to_json_pretty};

use super::{Catalog, FOLDER, Moves};
use crate::AssetDbError;
use crate::store::io_err;

pub(super) const ORIGINS: &str = "origins.json";

/// Of every file that has one.
pub(super) type Origins = BTreeMap<String, Origin>;

/// A file outside of the project, as it was when it was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    pub path: PathBuf,
    pub bytes: u64,
    /// Nanoseconds since 1970.
    pub modified: u64,
}

impl Origin {
    /// As it is now. Take this before reading the file, so that no change is ever missed.
    pub fn of(path: &Path) -> std::io::Result<Self> {
        Ok(Self::new(path.to_owned(), &path.metadata()?))
    }

    pub(super) fn new(path: PathBuf, about: &Metadata) -> Self {
        Self {
            path,
            bytes: about.len(),
            modified: modified(about),
        }
    }

    /// Whether it is there and has changed. One that is gone has nothing new to offer.
    fn is_newer(&self) -> bool {
        Self::of(&self.path).is_ok_and(|now| now != *self)
    }
}

/// New content for a file of the project, made from what is outside.
#[derive(Clone, Debug)]
pub struct NewVersion {
    /// In the project.
    pub path: String,
    pub data: Vec<u8>,
    pub origin: Origin,
}

pub(super) fn modified(about: &Metadata) -> u64 {
    let since = about.modified().ok();
    let since = since.and_then(|time| time.duration_since(UNIX_EPOCH).ok());
    since.map_or(0, |time| time.as_nanos() as u64)
}

/// Windows writes full paths as `\\?\C:\folder`, which nobody wants to read.
#[must_use]
pub fn plain_path(path: &Path) -> PathBuf {
    let text = path.to_str().and_then(|text| text.strip_prefix(r"\\?\"));
    match text {
        Some(text) if text.as_bytes().get(1) == Some(&b':') => PathBuf::from(text),
        _ => path.to_owned(),
    }
}

impl Catalog {
    /// Where a file came from, if it was brought in from outside of the project.
    pub fn origin_of(&self, path: &str) -> Option<&Origin> {
        self.origins.get(path)
    }

    /// Files whose origin has changed since they came, in order.
    pub fn outdated(&self) -> &[String] {
        &self.outdated
    }

    /// Plans putting new versions in the place of files. What holds more about them than their
    /// name, such as a level with their hash, follows.
    pub fn plan_versions(&self, new: Vec<NewVersion>) -> Result<Moves, AssetDbError> {
        for version in &new {
            if self.get(&version.path).is_none() {
                return Err(AssetDbError::NotFound(version.path.clone()));
            }
        }
        let mut plan = self.plan(Vec::new(), &[], &new)?;
        // They go on finding it under its name.
        plan.refused.clear();
        let origins = new.into_iter().map(|it| (it.path, Some(it.origin)));
        plan.origins = origins.collect();
        Ok(plan)
    }
}

/// Those that changed, of files that are there.
pub(super) fn outdated<'a>(origins: &Origins, there: impl Iterator<Item = &'a str>) -> Vec<String> {
    if origins.is_empty() {
        return Vec::new();
    }
    let there: HashSet<&str> = there.collect();
    let changed = origins
        .iter()
        .filter(|(path, origin)| there.contains(path.as_str()) && origin.is_newer());
    changed.map(|(path, _)| path.clone()).collect()
}

/// The project folder as the disk names it, without links in it. Ways are measured from there.
pub(super) fn start(root: &Path) -> PathBuf {
    plain_path(&root.canonicalize().unwrap_or_else(|_| root.to_owned()))
}

/// The way from `start` to `path`. On the same disk it does not name the folders above both,
/// so that it stays right for whoever has both in another place.
fn way(start: &Path, path: &Path) -> String {
    let both = start.components().zip(path.components());
    let shared = both.take_while(|(a, b)| a == b).count();
    let named = |part: &Component<'_>| matches!(part, Component::Normal(_));
    if !start.components().take(shared).any(|part| named(&part)) {
        return path.display().to_string();
    }
    let up = start.components().skip(shared).map(|_| "..".to_owned());
    let down = path.components().skip(shared);
    let down = down.map(|part| part.as_os_str().to_string_lossy().into_owned());
    up.chain(down).collect::<Vec<_>>().join("/")
}

/// The other way round.
fn arrive(start: &Path, way: &str) -> PathBuf {
    let mut out = start.to_owned();
    for part in Path::new(way).components() {
        match part {
            Component::ParentDir => drop(out.pop()),
            Component::CurDir => {}
            part => out.push(part),
        }
    }
    out
}

pub(super) fn read_origins(root: &Path) -> Result<Origins, AssetDbError> {
    let path = root.join(FOLDER).join(ORIGINS);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Origins::new()),
        Err(e) => return Err(io_err(&path, e)),
    };
    let bad = || AssetDbError::CorruptStore(format!("{} is not a list of origins", path.display()));
    let json = parse_json(&text).map_err(|_| bad())?;
    let start = start(root);
    let mut origins = Origins::new();
    for (file, about) in json.as_object().ok_or_else(bad)? {
        let field = |name| about.as_object().and_then(|about| about.get(name));
        let number = |name| field(name).and_then(JsonValue::as_u64).ok_or_else(bad);
        let from = field("from").and_then(JsonValue::as_str).ok_or_else(bad)?;
        let origin = Origin {
            path: arrive(&start, from),
            bytes: number("bytes")?,
            modified: number("modified")?,
        };
        origins.insert(file.clone(), origin);
    }
    Ok(origins)
}

pub(super) fn origins_text(root: &Path, origins: &Origins) -> Result<String, AssetDbError> {
    let start = start(root);
    let number = |value: u64| JsonValue::Int(i64::try_from(value).unwrap_or(i64::MAX));
    let entry = |origin: &Origin| {
        let from = JsonValue::String(way(&start, &origin.path));
        JsonValue::Object(BTreeMap::from([
            ("bytes".to_owned(), number(origin.bytes)),
            ("from".to_owned(), from),
            ("modified".to_owned(), number(origin.modified)),
        ]))
    };
    let all = origins
        .iter()
        .map(|(path, origin)| (path.clone(), entry(origin)));
    let json = JsonValue::Object(all.collect());
    let mut out = to_json_pretty(&json).map_err(|e| AssetDbError::CorruptStore(e.to_string()))?;
    out.push('\n');
    Ok(out)
}
