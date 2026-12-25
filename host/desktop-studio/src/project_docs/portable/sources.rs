//! Copies the files a project links to into `sources/` beside the exported
//! project and points the exported documents at the copies by relative path.
//! Linked material groups are found by name beside the project, so they keep
//! their names there. Each copy is recorded in the artifact index as `source://<path>` with its
//! size and SHA-256, so opening the project reports a damaged or replaced copy
//! and a later export verifies it. The original project and files are only
//! read.

use foundation::path::Canonical as _;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, BufRead, Read};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use foundation::file_id::FileId;
use foundation::sha256::sha256_reader;
use gis_core::gdal_native::{GdalOpenFlags, GdalRuntime};

use super::copy::{Expected, Output, collect, open_regular};
use crate::dcc_stage::Subject;
use crate::geo_real_import::{
    GEO_IMPORTED_TERRAIN_DOC_KEY, decode_remembered_terrain, encode_remembered_terrain,
};
use crate::material_graph::linked_group_files;
use crate::media_import;
use crate::project_docs::{
    artifact_index::{self, ArtifactIndex, ArtifactRecord},
    dcc_stage, media_ws,
};
use crate::session::StudioSessionData;
use crate::session::members::Folder;

const FOLDER: &str = "sources";
const URI_PREFIX: &str = "source://";
/// Longest name given to a copy, in bytes. Every file system allows 255, but
/// Windows also limits the whole path to 260 characters.
const MAX_NAME_BYTES: usize = 96;
/// Longest extension kept when a long name is cut.
const MAX_EXTENSION_BYTES: usize = 16;

/// The resolved folder of the project file `path`, if it exists.
pub(crate) fn project_folder(path: &Path) -> Option<PathBuf> {
    std::path::absolute(path)
        .ok()?
        .parent()?
        .canonical()
        .ok()
}

/// How a project in `folder` stores `path` if it is one of the copies beside
/// it. Every other path keeps the form it already has.
pub(crate) fn stored_form(index: &ArtifactIndex, folder: &Path, path: &Path) -> Option<String> {
    let record = index.by_path(path.strip_prefix(folder).ok()?.to_str()?)?;
    record
        .uri()
        .starts_with(URI_PREFIX)
        .then(|| record.path().to_owned())
}

/// One file a document links to.
struct Linked {
    /// What links it, for messages.
    label: String,
    path: PathBuf,
    /// Refuses a file whose dependencies the export would not carry.
    check: fn(&Path) -> Result<(), String>,
    /// Hash the document recorded for the file, if it records one.
    sha256: Option<String>,
    /// Names of the files beside it that are read with it.
    sidecars: Vec<String>,
    /// Give the copy a folder of its own, so its reader finds only its own
    /// companions there.
    own_folder: bool,
}

impl Linked {
    fn fail(&self, error: impl std::fmt::Display) -> String {
        format!(
            "portable export of {} '{}': {error}",
            self.label,
            self.path.display()
        )
    }
}

/// Where a document path leads from the project folder.
fn resolve(folder: &Path, path: &Path) -> Result<PathBuf, String> {
    std::path::absolute(folder.join(path)).map_err(|e| format!("{}: {e}", path.display()))
}

/// Every file the documents link to, as absolute paths.
fn linked_files(data: &StudioSessionData, folder: &Path) -> Result<Vec<Linked>, String> {
    let mut linked = Vec::new();
    if let Some(payload) = data.studio_doc(media_ws::DOC_KEY) {
        for (clip, path) in media_ws::footage_references(payload)
            .map_err(|e| super::invalid(media_ws::DOC_KEY, e))?
        {
            linked.push(Linked {
                label: format!("media clip {clip} footage"),
                path: resolve(folder, &path)?,
                check: media_import::check_self_contained,
                sha256: None,
                sidecars: Vec::new(),
                own_folder: false,
            });
        }
    }
    if let Some(payload) = data.studio_doc(GEO_IMPORTED_TERRAIN_DOC_KEY) {
        let terrain = decode_remembered_terrain(payload)
            .map_err(|e| super::invalid(GEO_IMPORTED_TERRAIN_DOC_KEY, e))?;
        let mut file = Linked {
            label: "imported terrain DEM".into(),
            path: resolve(folder, &terrain.dem_path)?,
            check: |_| Ok(()),
            sha256: terrain.source.map(|source| source.sha256),
            sidecars: Vec::new(),
            own_folder: true,
        };
        file.sidecars = raster_sidecars(&file.path).map_err(|e| file.fail(e))?;
        linked.push(file);
    }
    if let Some(payload) = data.studio_doc(dcc_stage::DOC_KEY) {
        let (state, _) =
            dcc_stage::parse_state(payload).map_err(|e| super::invalid(dcc_stage::DOC_KEY, e))?;
        for subject in [Subject::Usd, Subject::Rig, Subject::Character] {
            let Some(path) = subject.path(&state) else {
                continue;
            };
            let mut file = Linked {
                label: format!("DCC stage {}", subject.label()),
                path: resolve(folder, path)?,
                check: |_| Ok(()),
                sha256: None,
                sidecars: Vec::new(),
                own_folder: false,
            };
            if subject == Subject::Usd {
                file.check = single_layer_usda;
            } else {
                file.sidecars = stage_sidecars(subject, &file.path).map_err(|e| file.fail(e))?;
                file.own_folder = !file.sidecars.is_empty();
            }
            linked.push(file);
        }
    }
    Ok(linked)
}

/// The group files the material and its draft read, by their names beside the
/// project.
fn linked_groups(data: &StudioSessionData, folder: &Path) -> Result<BTreeSet<String>, String> {
    let material = data
        .material
        .as_deref()
        .and_then(|body| body.split_once("\ngraph\n"))
        .map(|(_, graph)| graph);
    let mut names = BTreeSet::new();
    for graph in [material, data.graph_draft.as_deref()]
        .into_iter()
        .flatten()
    {
        let files = linked_group_files(graph, folder)
            .map_err(|e| format!("portable export of linked groups: {e}"))?;
        names.extend(files);
    }
    Ok(names)
}

/// The files the DCC stage reads along with a rig or character, relative to
/// its folder.
fn stage_sidecars(subject: Subject, path: &Path) -> Result<Vec<String>, String> {
    let (folder, name) = open_parent(path).map_err(|e| describe(&e))?;
    open_regular(&folder, &name).map_err(|e| describe(&e))?;
    let base = folder.path();
    let resolved = base.join(&name);
    let path = resolved.as_path();
    let mut sidecars = Vec::new();
    for other in subject.files(path).map_err(|e| e.to_string())? {
        if other == path {
            continue;
        }
        let parts = other.strip_prefix(base).ok().and_then(|inside| {
            inside
                .components()
                .map(|c| match c {
                    Component::Normal(name) => name.to_str(),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()
        });
        let Some(parts) = parts else {
            return Err(format!(
                "it also reads '{}', which is not inside its folder",
                other.display()
            ));
        };
        sidecars.push(parts.join("/"));
    }
    Ok(sidecars)
}

/// A USD stage composes other layers and reads textures through `@path@`
/// asset references, and no backend lists all of them. Only a text layer
/// without any is known to be the whole stage.
fn single_layer_usda(path: &Path) -> Result<(), String> {
    let (folder, name) = open_parent(path).map_err(|e| describe(&e))?;
    let (file, _) = open_regular(&folder, &name).map_err(|e| describe(&e))?;
    let mut reader = io::BufReader::new(file);
    let mut line = Vec::new();
    let mut first = true;
    loop {
        line.clear();
        if reader
            .read_until(b'\n', &mut line)
            .map_err(|e| describe(&e))?
            == 0
        {
            break;
        }
        if first && !line.starts_with(b"#usda") {
            break;
        }
        first = false;
        if line.contains(&b'@') || line.windows(17).any(|w| w == b"templateAssetPath") {
            return Err(
                "it reads other layers or textures, which the export cannot list. \
                 Use a self-contained .usda"
                    .into(),
            );
        }
    }
    if first {
        return Err("it is not a text .usda layer, so what it reads cannot be listed".into());
    }
    Ok(())
}

/// The files GDAL reads along with a raster, all of which must sit beside it.
fn raster_sidecars(path: &Path) -> Result<Vec<String>, String> {
    let (folder, name) = open_parent(path).map_err(|e| describe(&e))?;
    let (file, _) = open_regular(&folder, &name).map_err(|e| describe(&e))?;
    let resolved = folder.path().join(&name);
    let path = resolved.as_path();
    let mut head = Vec::new();
    file.take(512)
        .read_to_end(&mut head)
        .map_err(|e| describe(&e))?;
    // A virtual raster names files whose own companions GDAL does not list.
    if head.windows(11).any(|w| w == b"<VRTDataset") {
        return Err("a virtual raster reads other files. Import the raster it names".into());
    }
    let dataset = GdalRuntime::global()
        .and_then(|gdal| gdal.open(path, GdalOpenFlags::RASTER_READONLY))
        .map_err(|e| e.to_string())?;
    let mut sidecars = Vec::new();
    for other in dataset.file_list().map_err(|e| e.to_string())? {
        if other == path {
            continue;
        }
        match other.file_name().and_then(|name| name.to_str()) {
            Some(name) if other.parent() == path.parent() => sidecars.push(name.to_owned()),
            _ => {
                return Err(format!(
                    "it also reads '{}', which is not beside it",
                    other.display()
                ));
            }
        }
    }
    Ok(sidecars)
}

/// Points the documents at the copies, by the path each one was found at.
fn repoint(
    data: &mut StudioSessionData,
    folder: &Path,
    placed: &BTreeMap<PathBuf, String>,
) -> Result<(), String> {
    let target = |path: &Path| {
        let path = resolve(folder, path)?;
        placed
            .get(&path)
            .cloned()
            .ok_or_else(|| format!("no portable copy of {}", path.display()))
    };
    if let Some(payload) = data.studio_doc(media_ws::DOC_KEY) {
        let text = media_ws::rewrite_footage(payload, target)
            .map_err(|e| super::invalid(media_ws::DOC_KEY, e))?;
        data.studio_docs.insert(media_ws::DOC_KEY.to_owned(), text);
    }
    if let Some(payload) = data.studio_doc(GEO_IMPORTED_TERRAIN_DOC_KEY) {
        let invalid = |e| super::invalid(GEO_IMPORTED_TERRAIN_DOC_KEY, e);
        let mut terrain = decode_remembered_terrain(payload).map_err(invalid)?;
        terrain.dem_path = target(&terrain.dem_path)?.into();
        let text = encode_remembered_terrain(&terrain).map_err(invalid)?;
        data.studio_docs
            .insert(GEO_IMPORTED_TERRAIN_DOC_KEY.to_owned(), text);
    }
    if let Some(payload) = data.studio_doc(dcc_stage::DOC_KEY) {
        let text = dcc_stage::rewrite_sources(payload, target)
            .map_err(|e| super::invalid(dcc_stage::DOC_KEY, e))?;
        data.studio_docs.insert(dcc_stage::DOC_KEY.to_owned(), text);
    }
    Ok(())
}

/// Fills `destination`, a new empty folder, with every file the project at
/// `source` records or links to, and repoints `data` at the copies.
pub(crate) fn export(
    data: &mut StudioSessionData,
    source: &Path,
    destination: &Path,
) -> Result<(), String> {
    let folder = source.parent().ok_or("missing project folder")?;
    let linked = linked_files(data, folder)?;
    let groups = linked_groups(data, folder)?;
    let index = data
        .studio_doc(artifact_index::DOC_KEY)
        .map(artifact_index::prepare)
        .transpose()
        .map_err(|e| super::invalid(artifact_index::DOC_KEY, e))?
        .map(|prepared| prepared.index().clone())
        .unwrap_or_default();
    let index = without_unused_sources(index, folder, &linked, &groups)?;
    set_index(data, &index)?;

    let output = collect(data, source, destination)?;
    let mut carried = Carried::new(folder, output, index);
    // Groups come first: their names are fixed.
    let result = groups
        .iter()
        .try_for_each(|name| {
            carried
                .group(name)
                .map_err(|e| format!("portable export of linked group '{name}': {e}"))
        })
        .and_then(|()| {
            linked
                .iter()
                .try_for_each(|file| carried.place(file).map_err(|e| file.fail(e)))
        })
        .and_then(|()| repoint(data, folder, &carried.placed))
        .and_then(|()| set_index(data, &carried.index))
        .and_then(|()| carried.finish());
    if result.is_err() {
        carried.output.discard();
    }
    result
}

/// An earlier export's copy that no document links to any more stays behind.
fn without_unused_sources(
    mut index: ArtifactIndex,
    folder: &Path,
    linked: &[Linked],
    groups: &BTreeSet<String>,
) -> Result<ArtifactIndex, String> {
    let used: BTreeSet<String> = linked
        .iter()
        .flat_map(|file| {
            let beside = file.sidecars.iter().map(|n| file.path.with_file_name(n));
            beside.chain([file.path.clone()])
        })
        .chain(groups.iter().map(|name| folder.join(name)))
        .filter_map(|path| stored_form(&index, folder, &path))
        .collect();
    let unused: Vec<String> = index
        .records()
        .filter(|r| r.uri().starts_with(URI_PREFIX) && !used.contains(r.path()))
        .map(|r| r.uri().to_owned())
        .collect();
    for uri in unused {
        index.remove(&uri);
    }
    Ok(index)
}

fn set_index(data: &mut StudioSessionData, index: &ArtifactIndex) -> Result<(), String> {
    if index.is_empty() {
        data.remove_studio_doc(artifact_index::DOC_KEY);
    } else {
        data.studio_docs.insert(
            artifact_index::DOC_KEY.to_owned(),
            artifact_index::encode(index)?,
        );
    }
    Ok(())
}

/// Names that differ only by case are one file on Windows.
fn folded(path: &str) -> String {
    path.to_uppercase().to_lowercase()
}

/// A name Linux and Windows can both hold, as close to `name` as that allows.
fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '%' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let cleaned = cleaned.trim_end_matches(['.', ' ']).trim_start_matches(' ');
    let (stem, extension) = split_extension(cleaned);
    let extension = if extension.len() > MAX_EXTENSION_BYTES {
        ""
    } else {
        extension
    };
    let stem = if extension.is_empty() { cleaned } else { stem };
    let mut end = stem.len().min(MAX_NAME_BYTES - extension.len());
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    let short = format!("{}{extension}", &stem[..end]);
    let short = short.trim_end_matches(['.', ' ']);
    if short.is_empty() {
        "file".into()
    } else if artifact_index::normalize_path(short).is_err() {
        // What is left to refuse is a reserved Windows device name.
        format!("_{short}")
    } else {
        short.to_owned()
    }
}

/// `name` itself, for a copy that other files find by name.
fn portable_name(name: &str) -> Result<&str, String> {
    if safe_name(name) == name {
        Ok(name)
    } else {
        Err(format!(
            "'{name}' is too long or not a name Windows can hold. Rename it"
        ))
    }
}

/// `("shot", ".mkv")`. A leading dot starts a name, not an extension.
fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(at) if at > 0 => name.split_at(at),
        _ => (name, ""),
    }
}

/// Which file a source was and how it stood, to notice one that changes
/// during the export.
#[derive(PartialEq)]
struct Revision {
    id: FileId,
    bytes: u64,
    modified: SystemTime,
    #[cfg(unix)]
    changed: (i64, i64),
}

impl Revision {
    fn of(file: &File) -> io::Result<Self> {
        let meta = file.metadata()?;
        Ok(Self {
            id: FileId::from_file(file)?,
            bytes: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            changed: {
                use std::os::unix::fs::MetadataExt;
                (meta.ctime(), meta.ctime_nsec())
            },
        })
    }

    /// The file `path` leads to now, which must not be a link itself.
    fn now(path: &Path) -> io::Result<Self> {
        let (folder, name) = open_parent(path)?;
        Self::of(&open_regular(&folder, &name)?.0)
    }
}

/// Size, SHA-256 and extension. Readers choose a format by the extension.
type ContentKey = (u64, String, String);

fn content_key(bytes: u64, sha256: &str, name: &str) -> ContentKey {
    let extension = folded(split_extension(name).1);
    (bytes, sha256.to_owned(), extension)
}

struct Source {
    folder: Folder,
    name: String,
    bytes: u64,
    sha256: String,
    seen: Revision,
}

/// Holds the folder of a linked file and returns its name there. The user
/// chose the file, so links on the way to its folder are followed: home folders
/// and media drives are often linked. The file itself may not be a link.
fn open_parent(path: &Path) -> io::Result<(Folder, String)> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let name = path
        .file_name()
        .ok_or(io::ErrorKind::InvalidInput)?
        .to_str()
        .ok_or_else(|| io::Error::other("file name is not valid UTF-8"))?
        .to_owned();
    let resolved = parent.canonical()?;
    Ok((Folder::open(resolved.clone(), &resolved)?, name))
}

/// Hashes a linked file, streaming it.
fn fingerprint(path: &Path) -> io::Result<Source> {
    let (folder, name) = open_parent(path)?;
    let (mut file, _) = open_regular(&folder, &name)?;
    let seen = Revision::of(&file)?;
    let (bytes, sha256) = sha256_reader(&mut file)?;
    if bytes != seen.bytes || Revision::of(&file)? != seen {
        return Err(io::Error::other("changed while it was being read"));
    }
    Ok(Source {
        folder,
        name,
        bytes,
        sha256,
        seen,
    })
}

struct Carried<'a> {
    /// The source project's folder.
    project: &'a Path,
    output: Output,
    /// Records of the exported project.
    index: ArtifactIndex,
    /// Folded paths of every file and folder in the export.
    taken: BTreeSet<String>,
    /// Spelling of the `sources` folder, following any recorded file in it.
    sources: String,
    /// Linked path to copy, relative to the exported project.
    placed: BTreeMap<PathBuf, String>,
    /// Content to copy, so equal content is stored once.
    content: BTreeMap<ContentKey, String>,
    seen: Vec<(PathBuf, Revision)>,
}

impl<'a> Carried<'a> {
    fn new(project: &'a Path, output: Output, index: ArtifactIndex) -> Self {
        let mut taken = BTreeSet::new();
        let mut sources = FOLDER.to_owned();
        let mut content = BTreeMap::new();
        for record in index.records() {
            let path = record.path();
            for (end, _) in path.match_indices('/') {
                taken.insert(folded(&path[..end]));
            }
            taken.insert(folded(path));
            if let Some((first, _)) = path.split_once('/')
                && folded(first) == FOLDER
            {
                first.clone_into(&mut sources);
            } else if folded(path) == FOLDER {
                sources = format!("{FOLDER}-files");
            }
            if record.uri().starts_with(URI_PREFIX) {
                let name = path.rsplit('/').next().unwrap_or(path);
                content.insert(
                    content_key(record.bytes(), record.sha256(), name),
                    path.to_owned(),
                );
            }
        }
        Self {
            project,
            output,
            index,
            taken,
            sources,
            placed: BTreeMap::new(),
            content,
            seen: Vec::new(),
        }
    }

    /// A file the artifact index already brought along.
    fn recorded(&self, path: &Path) -> Option<String> {
        let relative = path.strip_prefix(self.project).ok()?.to_str()?;
        let record = self.index.by_path(relative)?;
        (Path::new(record.path()) == Path::new(relative)).then(|| record.path().to_owned())
    }

    /// A name in `dir` that no other copy has, adding a number if needed.
    fn free(&self, dir: &str, name: &str) -> String {
        let (stem, extension) = split_extension(name);
        let mut candidate = format!("{dir}/{name}");
        let mut number = 1;
        while self.taken.contains(&folded(&candidate)) {
            number += 1;
            candidate = format!("{dir}/{stem}-{number}{extension}");
        }
        candidate
    }

    fn place(&mut self, file: &Linked) -> Result<(), String> {
        if self.placed.contains_key(&file.path) {
            return Ok(());
        }
        // Missing, linked and unreadable files are reported before their
        // content is looked at.
        let source = fingerprint(&file.path).map_err(|e| describe(&e))?;
        if file
            .sha256
            .as_ref()
            .is_some_and(|sha| *sha != source.sha256)
        {
            return Err("it changed since it was imported. Import it again".into());
        }
        (file.check)(&source.folder.path().join(&source.name))?;
        let copy = match self.recorded(&file.path) {
            Some(copy) => copy,
            None => self.carry(file, &source)?,
        };
        for name in &file.sidecars {
            let path = file.path.with_file_name(name);
            let source = fingerprint(&path).map_err(|e| format!("{name}: {}", describe(&e)))?;
            name.split('/')
                .try_for_each(|part| portable_name(part).map(drop))?;
            let target = match copy.rsplit_once('/') {
                Some((dir, _)) => format!("{dir}/{name}"),
                None => name.to_owned(),
            };
            if self.recorded(&path).as_ref() != Some(&target) {
                if self.taken.contains(&folded(&target)) {
                    return Err(format!("its companion '{name}' collides with another copy"));
                }
                self.copy(&source, &target)?;
            }
            self.seen.push((path, source.seen));
        }
        self.seen.push((file.path.clone(), source.seen));
        self.placed.insert(file.path.clone(), copy);
        Ok(())
    }

    /// Copies a linked group to the same name beside the exported project.
    fn group(&mut self, name: &str) -> Result<(), String> {
        let path = self.project.join(name);
        let source = fingerprint(&path).map_err(|e| describe(&e))?;
        portable_name(name)?;
        if self.recorded(&path).is_none() {
            if self.taken.contains(&folded(name)) {
                return Err("its name collides with another copy".into());
            }
            self.copy(&source, name)?;
        }
        self.seen.push((path, source.seen));
        Ok(())
    }

    /// Copies a linked file into `sources`, sharing an equal file's copy.
    fn carry(&mut self, file: &Linked, source: &Source) -> Result<String, String> {
        let alone = !file.own_folder && file.sidecars.is_empty();
        let key = content_key(source.bytes, &source.sha256, &source.name);
        if alone && let Some(copy) = self.content.get(&key) {
            return Ok(copy.clone());
        }
        // Companions are found by name, so it cannot be changed under them.
        let name = if file.sidecars.is_empty() {
            safe_name(&source.name)
        } else {
            portable_name(&source.name)?.to_owned()
        };
        let dir = if file.own_folder {
            self.free(&self.sources, split_extension(&name).0)
        } else {
            self.sources.clone()
        };
        let target = self.free(&dir, &name);
        self.copy(source, &target)?;
        if alone {
            self.content.insert(key, target.clone());
        }
        Ok(target)
    }

    /// Copies `source` to `target`, relative to the export, and records it.
    fn copy(&mut self, source: &Source, target: &str) -> Result<(), String> {
        let record = ArtifactRecord::new(
            &format!("{URI_PREFIX}{target}"),
            target,
            &source.sha256,
            source.bytes,
        )?;
        self.index.insert(record)?;
        let (dir, name) = target.rsplit_once('/').unwrap_or(("", target));
        let expected = Expected {
            bytes: source.bytes,
            sha256: &source.sha256,
            differs: "changed while it was being exported",
        };
        self.output
            .copy(&source.folder, &source.name, dir, name, &expected)
            .map_err(|e| e.to_string())?;
        for (end, _) in target.match_indices('/') {
            self.taken.insert(folded(&target[..end]));
        }
        self.taken.insert(folded(target));
        Ok(())
    }

    /// Makes the copies durable after checking that no source changed since it
    /// was copied.
    fn finish(&self) -> Result<(), String> {
        for (path, before) in &self.seen {
            // Through the linked path again, so a retargeted folder link shows.
            if !Revision::now(path).is_ok_and(|now| now == *before) {
                return Err(format!(
                    "portable export: '{}' changed while it was being exported",
                    path.display()
                ));
            }
        }
        self.output
            .sync()
            .map_err(|e| format!("sync portable folder: {e}"))
    }
}

fn describe(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => "the file is missing".into(),
        _ => error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_names_fit_linux_and_windows() {
        for (name, safe) in [
            ("shot.mkv", "shot.mkv"),
            ("Shot — Café 01.mkv", "Shot — Café 01.mkv"),
            ("a<b>c:d\"e\\f|g?h*i%j\tk.mov", "a_b_c_d_e_f_g_h_i_j_k.mov"),
            ("trailing. . .", "trailing"),
            ("  padded.mkv ", "padded.mkv"),
            ("CON", "_CON"),
            ("nul.tar.gz", "_nul.tar.gz"),
            ("Com7 .mkv", "_Com7 .mkv"),
            ("console.mkv", "console.mkv"),
            (".hidden", ".hidden"),
            ("...", "file"),
            ("", "file"),
        ] {
            assert_eq!(safe_name(name), safe, "{name:?}");
        }
        for long in [
            format!("{}.mkv", "a".repeat(300)),
            format!("{}.mkv", "é".repeat(200)),
            format!("x.{}", "b".repeat(300)),
        ] {
            let safe = safe_name(&long);
            assert!(safe.len() <= MAX_NAME_BYTES, "{safe:?}");
            assert!(artifact_index::normalize_path(&safe).is_ok(), "{safe:?}");
            assert_eq!(
                safe.ends_with(".mkv"),
                long.ends_with(".mkv"),
                "kept {safe:?}"
            );
        }
    }

    #[test]
    fn a_linking_document_that_cannot_be_read_stops_the_export() {
        for key in [
            media_ws::DOC_KEY,
            GEO_IMPORTED_TERRAIN_DOC_KEY,
            dcc_stage::DOC_KEY,
        ] {
            let mut data = StudioSessionData::from_text("BSSESSION 1\n").unwrap();
            data.set_studio_doc(key, "corrupted".into()).unwrap();
            let error = linked_files(&data, Path::new("/")).map(drop).unwrap_err();
            assert!(error.contains(&format!("'{key}' invalid")), "{error}");
        }
    }

    #[test]
    fn a_name_that_differs_only_by_case_gets_a_number() {
        let root = crate::scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "portable-case",
        )
        .canonical()
        .unwrap();
        let data = StudioSessionData::from_text("BSSESSION 1\n").unwrap();
        let output = collect(&data, &root.join("a.bsproject"), &root).unwrap();
        let mut index = ArtifactIndex::new();
        let record = ArtifactRecord::new("out://a", "Sources/Shot.mkv", &"0".repeat(64), 1);
        index.insert(record.unwrap()).unwrap();
        let carried = Carried::new(&root, output, index);
        // The recorded folder's spelling is followed, as Windows has only one.
        assert_eq!(
            carried.free(&carried.sources, "SHOT.MKV"),
            "Sources/SHOT-2.MKV"
        );
        drop(carried);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_source_that_changes_stops_the_export() {
        let root = crate::scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "portable-sources",
        )
        .canonical()
        .unwrap();
        let (project, out, file) = (root.join("project"), root.join("out"), root.join("a.bin"));
        std::fs::create_dir(&project).unwrap();
        std::fs::create_dir(&out).unwrap();
        std::fs::write(&file, "before").unwrap();
        let data = StudioSessionData::from_text("BSSESSION 1\n").unwrap();
        let output = collect(&data, &project.join("a.bsproject"), &out).unwrap();
        let mut carried = Carried::new(&project, output, ArtifactIndex::new());

        // Replaced between hashing and copying.
        let stale = fingerprint(&file).unwrap();
        std::fs::write(&file, "after!").unwrap();
        let error = carried.copy(&stale, "sources/a.bin").unwrap_err();
        assert!(
            error.contains("changed while it was being exported"),
            "{error}"
        );

        // Replaced after copying.
        let linked = Linked {
            label: "test".into(),
            path: file.clone(),
            check: |_| Ok(()),
            sha256: None,
            sidecars: Vec::new(),
            own_folder: false,
        };
        carried.sources = "again".into();
        carried.place(&linked).unwrap();
        carried.finish().unwrap();
        std::fs::write(&file, "later").unwrap();
        let error = carried.finish().unwrap_err();
        assert!(
            error.contains("changed while it was being exported"),
            "{error}"
        );
        assert!(error.contains("a.bin"), "{error}");
        drop((stale, carried));
        std::fs::remove_dir_all(root).unwrap();
    }
}
