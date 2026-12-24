//! Copies the files a project links to into `sources/` beside the exported
//! project and points the exported documents at the copies by relative path.
//! Each copy is recorded in the artifact index as `source://<path>` with its
//! size and SHA-256, so opening the project reports a damaged or replaced copy
//! and a later export verifies it. The original project and files are only
//! read.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};

use foundation::sha256::sha256_reader;

use super::copy::{Expected, Output, collect, open_regular, open_root};
use crate::media_import;
use crate::project_docs::{
    artifact_index::{self, ArtifactIndex, ArtifactRecord},
    media_ws,
};
use crate::session::StudioSessionData;
use crate::session::storage::same_object;

const FOLDER: &str = "sources";
const URI_PREFIX: &str = "source://";
/// Longest name given to a copy, in bytes. Every file system allows 255, but
/// Windows also limits the whole path to 260 characters.
const MAX_NAME_BYTES: usize = 96;
/// Longest extension kept when a long name is cut.
const MAX_EXTENSION_BYTES: usize = 16;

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
            });
        }
    }
    Ok(linked)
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
    let index = data
        .studio_doc(artifact_index::DOC_KEY)
        .map(artifact_index::prepare)
        .transpose()
        .map_err(|e| super::invalid(artifact_index::DOC_KEY, e))?
        .map(|prepared| prepared.index().clone())
        .unwrap_or_default();
    let index = without_unused_sources(index, folder, &linked)?;
    set_index(data, &index)?;

    let output = collect(data, source, destination)?;
    let mut carried = Carried::new(folder, output, index);
    let result = linked
        .iter()
        .try_for_each(|file| carried.place(file).map_err(|e| file.fail(e)))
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
) -> Result<ArtifactIndex, String> {
    let used: BTreeSet<String> = linked
        .iter()
        .filter_map(|file| stored_form(&index, folder, &file.path))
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

/// `("shot", ".mkv")`. A leading dot starts a name, not an extension.
fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(at) if at > 0 => name.split_at(at),
        _ => (name, ""),
    }
}

fn unchanged(before: &Metadata, now: &Metadata) -> bool {
    #[cfg(unix)]
    let status = {
        use std::os::unix::fs::MetadataExt;
        (before.ctime(), before.ctime_nsec()) == (now.ctime(), now.ctime_nsec())
    };
    #[cfg(not(unix))]
    let status = true;
    status
        && same_object(before, now)
        && before.len() == now.len()
        && before.modified().ok() == now.modified().ok()
}

struct Source {
    folder: crate::session::members::Folder,
    name: String,
    bytes: u64,
    sha256: String,
    seen: Metadata,
}

/// Hashes a linked file, streaming it.
fn fingerprint(path: &Path) -> io::Result<Source> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let name = path
        .file_name()
        .ok_or(io::ErrorKind::InvalidInput)?
        .to_str()
        .ok_or_else(|| io::Error::other("file name is not valid UTF-8"))?
        .to_owned();
    let folder = open_root(parent)?;
    let (mut file, seen) = open_regular(&folder, &name)?;
    let (bytes, sha256) = sha256_reader(&mut file)?;
    if bytes != seen.len() || !unchanged(&seen, &file.metadata()?) {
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
    /// Size and SHA-256 to copy, so equal content is stored once.
    content: BTreeMap<(u64, String), String>,
    seen: Vec<(PathBuf, Metadata)>,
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
                content.insert(
                    (record.bytes(), record.sha256().to_owned()),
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
        (file.check)(&file.path)?;
        if let Some(copy) = self.recorded(&file.path) {
            self.seen.push((file.path.clone(), source.seen));
            self.placed.insert(file.path.clone(), copy);
            return Ok(());
        }
        let key = (source.bytes, source.sha256.clone());
        let copy = match self.content.get(&key) {
            Some(copy) => copy.clone(),
            None => {
                let target = self.free(&self.sources, &safe_name(&source.name));
                self.copy(&source, &target)?;
                self.content.insert(key, target.clone());
                target
            }
        };
        self.seen.push((file.path.clone(), source.seen));
        self.placed.insert(file.path.clone(), copy);
        Ok(())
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
            if !path
                .symlink_metadata()
                .is_ok_and(|now| unchanged(before, &now))
            {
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
    fn a_source_that_changes_stops_the_export() {
        let root = crate::scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "portable-sources",
        )
        .canonicalize()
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
        std::fs::remove_dir_all(root).unwrap();
    }
}
