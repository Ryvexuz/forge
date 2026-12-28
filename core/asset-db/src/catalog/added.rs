//! New files: copies of those in the project, and files from elsewhere.
//!
//! Files that are copied together keep belonging together: a model in a copied folder uses the
//! pictures in the copy. What they need from anywhere else they go on using. Files from elsewhere
//! bring what they need along.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use super::moves::{Content, change_files, lock, refused, visible_path};
use super::origins::{ORIGINS, Origin, Origins, origins_text, plain_path, start};
use super::{
    Catalog, Format, LABELS, Labels, NewContent, NewFile, extension_of, file_name, folder_of,
    labels_text,
};
use crate::store::io_err;
use crate::{AssetDbError, sha256_hex, sha256_reader};

/// So many files come in at once at the most.
const MOST: usize = 100_000;

/// One new file.
#[derive(Clone, Debug, PartialEq, Eq)]
struct New {
    /// Where its content is.
    source: PathBuf,
    /// The same as if it was in the project, to understand what it names.
    from: String,
    to: String,
    bytes: u64,
    /// If it has to name other files than the original does.
    data: Option<Vec<u8>>,
}

/// Planned new files. Show what is special about them, then give it to [`Catalog::add`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Additions {
    files: Vec<New>,
    folders: Vec<String>,
    /// Labels for the new files.
    labels: Labels,
    /// Where they came from, if a new version could take their place later.
    origins: Origins,
    /// Files that got another name, because theirs was taken: the name and the new path.
    pub renamed: Vec<(String, String)>,
    /// Files that are in the project already, with the same content. They are used as they are.
    pub same: Vec<(String, String)>,
    /// Files that came along because another one needs them: that one, and the new path.
    pub brought: Vec<(String, String)>,
    /// What cannot be added, with the reason.
    pub skipped: Vec<(String, String)>,
    /// New files that need something that is not there, and what that is.
    pub missing: Vec<(String, String)>,
    /// New files that cannot be read or changed, with the reason. They come along as they are.
    pub damaged: Vec<(String, String)>,
}

impl Additions {
    /// The new files, in order.
    pub fn files(&self) -> impl ExactSizeIterator<Item = &str> {
        self.files.iter().map(|file| file.to.as_str())
    }

    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|file| file.bytes).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.folders.is_empty()
    }

    /// Only what is special about them.
    #[must_use]
    pub fn without_files(self) -> Self {
        Self {
            files: Vec::new(),
            folders: Vec::new(),
            labels: Labels::new(),
            origins: Origins::new(),
            ..self
        }
    }

    /// Says for files that were made from others where those are. `real` gets the path of each file
    /// that came, and answers with what it was made from.
    pub fn made_from(&mut self, real: impl Fn(&Path) -> Option<Origin>) {
        for origin in self.origins.values_mut() {
            if let Some(real) = real(&origin.path) {
                *origin = real;
            }
        }
    }
}

/// Finds names that nobody has yet. Windows and macOS see `Oak.png` and `oak.png` as one file.
struct Taken<'a> {
    root: &'a Path,
    lower: HashSet<String>,
}

impl Taken<'_> {
    fn is(&self, path: &str) -> bool {
        self.lower.contains(&path.to_lowercase())
            // The list leaves some out, such as links.
            || self.root.join(path).symlink_metadata().is_ok()
    }

    /// `path`, or the same with a number: `oak.png`, `oak 2.png`, `oak 3.png`.
    fn free(&mut self, path: &str, folder: bool) -> String {
        let mut out = path.to_owned();
        if self.is(path) {
            let (above, name) = (folder_of(path), file_name(path));
            let (stem, ending) = match name.rsplit_once('.') {
                Some((stem, ending)) if !folder && !stem.is_empty() => (stem, format!(".{ending}")),
                _ => (name, String::new()),
            };
            let counted = stem.rsplit_once(' ').and_then(|(stem, number)| {
                let plain = !number.starts_with('0');
                Some((stem, number.parse::<u32>().ok().filter(|_| plain)?))
            });
            let (stem, first) = counted.map_or((stem, 2), |(stem, n)| (stem, n.saturating_add(1)));
            let start = if above.is_empty() { "" } else { "/" };
            let mut names = (first..).map(|n| format!("{above}{start}{stem} {n}{ending}"));
            out = names.find(|name| !self.is(name)).unwrap_or(out);
        }
        self.lower.insert(out.to_lowercase());
        out
    }
}

/// A path anywhere on the disk, as if the whole disk was a project.
fn as_inside(path: &Path) -> Option<(PathBuf, String)> {
    let mut start = PathBuf::new();
    let mut parts = Vec::new();
    for part in path.components() {
        match part {
            std::path::Component::Normal(part) => parts.push(part.to_str()?),
            std::path::Component::CurDir | std::path::Component::ParentDir => return None,
            other => start.push(other),
        }
    }
    (!parts.is_empty()).then(|| (start, parts.join("/")))
}

impl Catalog {
    fn taken(&self) -> Taken<'_> {
        let files = self.listing.entries.iter().map(|entry| entry.lower.clone());
        let folders = self.listing.folders.iter().map(|path| path.to_lowercase());
        Taken {
            root: &self.root,
            lower: files.chain(folders).collect(),
        }
    }

    /// Plans copies of files and whole folders in the folder `into`. Each gets a free name.
    /// The list should be fresh, so call [`Self::refresh`] before.
    pub fn plan_copy(&self, paths: &[&str], into: &str) -> Result<Additions, AssetDbError> {
        if !self.has_folder(into) {
            return Err(AssetDbError::NotFound(into.to_owned()));
        }
        let (mut plan, mut taken) = (Additions::default(), self.taken());
        let place = |name: &str| match into {
            "" => name.to_owned(),
            into => format!("{into}/{name}"),
        };
        for &path in paths {
            // In a folder that is copied anyway.
            let within = |top: &&str| path.strip_prefix(*top).is_some_and(|r| r.starts_with('/'));
            if paths.iter().any(within) {
                continue;
            }
            let copied: Vec<(&str, String)> = if let Some(entry) = self.get(path) {
                vec![(&entry.path, taken.free(&place(file_name(path)), false))]
            } else if !path.is_empty() && self.has_folder(path) {
                let to = taken.free(&place(file_name(path)), true);
                let below = self.folders_inside(path).iter();
                let folders = below.map(|it| format!("{to}{}", &it[path.len()..]));
                plan.folders.push(to.clone());
                plan.folders.extend(folders);
                let files = self.inside(path).iter();
                (files.map(|it| (&*it.path, format!("{to}{}", &it.path[path.len()..])))).collect()
            } else {
                return Err(AssetDbError::NotFound(path.to_owned()));
            };
            for (from, to) in copied {
                visible_path(&to)?;
                if let Some(labels) = self.labels.get(from) {
                    plan.labels.insert(to.clone(), labels.clone());
                }
                plan.files.push(New {
                    source: self.root.join(from),
                    from: from.to_owned(),
                    bytes: self.get(from).map_or(0, |entry| entry.bytes),
                    data: None,
                    to,
                });
            }
        }
        let uses: Vec<Vec<String>> = (plan.files.iter())
            .map(|file| self.uses(&file.from).to_vec())
            .collect();
        self.link(&mut plan, &uses, &HashMap::new());
        Ok(plan)
    }

    /// Plans bringing files and folders from anywhere on the disk into the folder `into`, with
    /// everything that they need. What is there already with the same content is not added again.
    /// This reads the files, which can take a while.
    pub fn plan_import(&self, paths: &[PathBuf], into: &str) -> Result<Additions, AssetDbError> {
        if !self.has_folder(into) {
            return Err(AssetDbError::NotFound(into.to_owned()));
        }
        let (mut plan, mut taken) = (Additions::default(), self.taken());
        let mut known = HashSet::new();
        // Disk, path on it, wanted place in the project, and the file that needs it.
        let mut open: VecDeque<(PathBuf, String, String, Option<String>)> = VecDeque::new();
        for path in paths {
            let shown = || path.display().to_string();
            let full = path.canonicalize().map_err(|e| e.to_string());
            let inside = full.map(|full| as_inside(&plain_path(&full)));
            let (disk, from) = match inside {
                Ok(Some(inside)) => inside,
                Ok(None) => {
                    let reason = "the name is not valid Unicode".to_owned();
                    plan.skipped.push((shown(), reason));
                    continue;
                }
                Err(reason) => {
                    plan.skipped.push((shown(), reason));
                    continue;
                }
            };
            let name = file_name(&from).to_owned();
            let to = match into {
                "" => name.clone(),
                into => format!("{into}/{name}"),
            };
            if disk.join(&from).is_dir() {
                if start(&self.root).starts_with(disk.join(&from)) {
                    let reason = "the project is in this folder".to_owned();
                    plan.skipped.push((shown(), reason));
                    continue;
                }
                let free = taken.free(&to, true);
                if free != to {
                    plan.renamed.push((name, free.clone()));
                }
                walk_outside(&disk, &from, &free, &mut plan, &mut open);
            } else {
                open.push_back((disk, from, to, None));
            }
        }

        // Pseudo paths of files that are here already, or that nobody found.
        let mut elsewhere: HashMap<String, String> = HashMap::new();
        let mut uses = Vec::new();
        while let Some((disk, from, to, user)) = open.pop_front() {
            if !known.insert(from.clone()) {
                continue;
            }
            if known.len() > MOST {
                return refused(format!("these are more than {MOST} files"));
            }
            let source = disk.join(&from);
            let shown = source.display().to_string();
            if let Err(error) = visible_path(&to) {
                plan.skipped.push((shown, error.to_string()));
                continue;
            }
            let about = match source.metadata() {
                Ok(about) => about,
                Err(error) => {
                    plan.skipped.push((shown, error.to_string()));
                    continue;
                }
            };
            if self.is_same(&source, about.len(), &to) {
                elsewhere.insert(from, to.clone());
                plan.same.push((shown, to));
                continue;
            }
            let free = taken.free(&to, false);
            if free != to {
                plan.renamed.push((file_name(&to).to_owned(), free.clone()));
            }
            if let Some(user) = user {
                plan.brought.push((user, free.clone()));
            }
            let mut needs = Vec::new();
            let lower = from.to_lowercase();
            if let Some(format) = self.formats.get(extension_of(&lower)) {
                let read = File::open(&source).map_err(|e| e.to_string());
                match read.and_then(|mut file| read_uses(&**format, &from, &mut file)) {
                    Ok(found) => needs = found,
                    Err(problem) => plan.damaged.push((free.clone(), problem)),
                }
            }
            for need in &needs {
                // Some formats name files from the project folder.
                if self.get(need).is_some() {
                    elsewhere.insert(need.clone(), need.clone());
                    continue;
                }
                let folder = folder_of(&from);
                let beside = need
                    .strip_prefix(folder)
                    .and_then(|it| it.strip_prefix('/'));
                let rest = beside.unwrap_or(file_name(need));
                let there = match folder_of(&free) {
                    "" => rest.to_owned(),
                    folder => format!("{folder}/{rest}"),
                };
                if disk.join(need).is_file() {
                    open.push_back((disk.clone(), need.clone(), there, Some(free.clone())));
                } else {
                    plan.missing.push((free.clone(), need.clone()));
                    // Where it belongs once somebody finds it.
                    if beside.is_none() && need.contains('/') && !folder.is_empty() {
                        elsewhere.entry(need.clone()).or_insert(there);
                    }
                }
            }
            // Those that need others would have to come with all of them again.
            if needs.is_empty() {
                let origin = Origin::new(source.clone(), &about);
                plan.origins.insert(free.clone(), origin);
            }
            uses.push(needs);
            plan.files.push(New {
                source,
                from,
                bytes: about.len(),
                data: None,
                to: free,
            });
        }
        self.link(&mut plan, &uses, &elsewhere);
        Ok(plan)
    }

    /// Whether `to` is there and has the same content as `source`.
    fn is_same(&self, source: &Path, bytes: u64, to: &str) -> bool {
        let sum = |path: &Path| sha256_reader(&mut File::open(path).ok()?).ok();
        self.get(to).is_some_and(|entry| {
            entry.bytes == bytes
                && sum(source).is_some_and(|new| Some(new) == sum(&self.root.join(to)))
        })
    }

    /// Changes what the new files name. `uses` are of each of them, and `elsewhere` is where else
    /// something is now. Files that cannot be changed go on naming what they did.
    fn link(
        &self,
        plan: &mut Additions,
        uses: &[Vec<String>],
        elsewhere: &HashMap<String, String>,
    ) {
        let new: HashMap<String, usize> = (plan.files.iter().enumerate())
            .map(|(at, file)| (file.from.clone(), at))
            .collect();
        // Each after what it uses, because a level may hold the hash of its models.
        let (mut order, mut seen) = (Vec::new(), vec![false; plan.files.len()]);
        for first in 0..plan.files.len() {
            let mut stack = vec![(first, false)];
            while let Some((at, done)) = stack.pop() {
                if done {
                    order.push(at);
                } else if !std::mem::replace(&mut seen[at], true) {
                    stack.push((at, true));
                    let used = uses[at].iter().filter_map(|used| new.get(used));
                    stack.extend(used.map(|&at| (at, false)));
                }
            }
        }
        let mut contents: HashMap<usize, NewContent> = HashMap::new();
        for at in order {
            let file = &plan.files[at];
            let elsewhere = |path: &str| {
                let to = elsewhere.get(path)?;
                (to != path).then_some(to)
            };
            let touched = |used: &String| {
                (new.get(used)).is_some_and(|&it| {
                    contents.contains_key(&it) || plan.files[it].to != plan.files[it].from
                }) || elsewhere(used).is_some()
            };
            let moved = folder_of(&file.from) != folder_of(&file.to);
            if uses[at].is_empty() || !(moved || uses[at].iter().any(touched)) {
                continue;
            }
            let Some(format) = self.formats.get(extension_of(&file.from.to_lowercase())) else {
                continue;
            };
            let files = |old: &str| match new.get(old) {
                Some(&at) => Some(NewFile {
                    path: plan.files[at].to.clone(),
                    content: contents.get(&at).cloned(),
                }),
                None => elsewhere(old).map(|to| NewFile {
                    path: to.clone(),
                    content: None,
                }),
            };
            let changed = fs::read(&file.source)
                .map_err(|e| e.to_string())
                .and_then(|data| {
                    let new = format.relink(&file.from, &file.to, &data, &files)?;
                    Ok(new.map(|new| (sha256_hex(&data), new)))
                });
            match changed {
                Ok(None) => {}
                Ok(Some((before, data))) => {
                    let content = NewContent {
                        before,
                        after: sha256_hex(&data),
                        bytes: data.len() as u64,
                    };
                    contents.insert(at, content);
                    plan.files[at].data = Some(data);
                }
                Err(problem) => plan.damaged.push((file.to.clone(), problem)),
            }
        }
    }

    /// Carries out a plan and refreshes the list. Nothing is added if any part of it fails.
    /// Returns the new folders and then the new files, without what is inside of new folders, so
    /// that [`Self::remove`] takes them away again.
    pub fn add(&mut self, plan: Additions) -> Result<Vec<String>, AssetDbError> {
        let _lock = lock(&self.root)?;
        for path in plan.files().chain(plan.folders.iter().map(String::as_str)) {
            if self.root.join(path).symlink_metadata().is_ok() {
                return refused(format!("there is already a file `{path}`"));
            }
        }
        let mut labels = Labels::clone(&self.labels);
        labels.extend(plan.labels);
        let new_labels = labels_text(&labels)?;
        let labels_path = format!("{}/{LABELS}", super::FOLDER);
        let mut origins = Origins::clone(&self.origins);
        for file in &plan.files {
            // What was here before may have had one.
            origins.remove(&file.to);
        }
        origins.extend(plan.origins);
        let new_origins = origins_text(&self.root, &origins)?;
        let origins_path = format!("{}/{ORIGINS}", super::FOLDER);
        let above = plan.files.iter().map(|file| folder_of(&file.to));
        let made = plan.folders.iter().map(String::as_str);
        let new_folders = self.new_folders(made.chain(above));

        // By the new path, because one file can have several copies.
        let mut files: BTreeMap<&str, (&str, Content<'_>)> = (plan.files.iter())
            .map(|file| {
                let content = match &file.data {
                    Some(data) => Content::Added(data),
                    None => Content::Copied(&file.source),
                };
                (file.to.as_str(), (file.to.as_str(), content))
            })
            .collect();
        if labels != *self.labels {
            files.insert(
                &labels_path,
                (&labels_path, Content::Changed(new_labels.as_bytes())),
            );
        }
        if origins != *self.origins {
            let content = self.own_file(&origins_path, &new_origins);
            files.insert(&origins_path, (&origins_path, content));
        }
        let make = || {
            plan.folders.iter().try_for_each(|folder| {
                let full = self.root.join(folder);
                fs::create_dir_all(&full).map_err(|e| io_err(&full, e))
            })
        };
        if let Err(error) = make().and_then(|()| change_files(&self.root, &files)) {
            self.remove_empty(&new_folders);
            return Err(error);
        }
        self.labels = labels.into();
        self.origins = origins.into();
        let new: BTreeSet<&str> = new_folders.iter().map(String::as_str).collect();
        let all = new.iter().copied().chain(files.keys().copied());
        let tops = all.filter(|path| {
            let own = *path == labels_path || *path == origins_path;
            !own && !new.contains(folder_of(path))
        });
        let tops: Vec<String> = tops.map(str::to_owned).collect();
        self.refresh()?;
        Ok(tops)
    }
}

/// Everything in a folder outside, but nothing hidden and no links.
fn walk_outside(
    disk: &Path,
    from: &str,
    to: &str,
    plan: &mut Additions,
    open: &mut VecDeque<(PathBuf, String, String, Option<String>)>,
) {
    plan.folders.push(to.to_owned());
    let folder = disk.join(from);
    let list = match fs::read_dir(&folder) {
        Ok(list) => list,
        Err(error) => {
            let shown = folder.display().to_string();
            plan.skipped.push((shown, error.to_string()));
            return;
        }
    };
    let mut items: Vec<_> = list.flatten().collect();
    items.sort_by_key(std::fs::DirEntry::file_name);
    for item in items {
        let name = item.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || open.len() > MOST {
            continue;
        }
        let (from, to) = (format!("{from}/{name}"), format!("{to}/{name}"));
        match item.file_type() {
            Ok(it) if it.is_dir() => walk_outside(disk, &from, &to, plan, open),
            Ok(it) if it.is_file() => open.push_back((disk.to_owned(), from, to, None)),
            _ => {
                let reason = "links and devices are left out".to_owned();
                plan.skipped
                    .push((item.path().display().to_string(), reason));
            }
        }
    }
}

fn read_uses(format: &dyn Format, path: &str, file: &mut File) -> Result<Vec<String>, String> {
    // A broken file may surprise the code that reads it.
    let read = std::panic::AssertUnwindSafe(|| format.read(path, file));
    let details = std::panic::catch_unwind(read)
        .unwrap_or_else(|_| Err("the file could not be understood".to_owned()))?;
    let uses: BTreeSet<String> = details.uses.into_iter().collect();
    Ok(uses.into_iter().collect())
}
