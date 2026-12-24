//! The verified copy into a portable folder, used for the files the artifact
//! index records ([`collect`]) and for linked sources ([`super::sources`]).
//! Each copy must match an expected size and SHA-256.

use std::collections::BTreeMap;
use std::fs::{self, File, Metadata};
use std::io::{self, Read, Write};
use std::path::Path;

use foundation::sha256::Sha256Hasher;

use super::artifact_index::{self, ArtifactRecord};
use crate::agent_studio_tools::access::is_link;
use crate::session::StudioSessionData;
use crate::session::members::Folder;
use crate::session::storage::same_object;

/// Copies every indexed file from the folder of `source`, the resolved project
/// file, to the same relative path under `destination`, a new empty folder.
/// On failure, whatever this call created is removed again.
pub(crate) fn collect(
    data: &StudioSessionData,
    source: &Path,
    destination: &Path,
) -> Result<Output, String> {
    let index = data
        .studio_doc(artifact_index::DOC_KEY)
        .map(artifact_index::prepare)
        .transpose()
        .map_err(|e| {
            format!(
                "project document '{}' invalid: {e}",
                artifact_index::DOC_KEY
            )
        })?
        .map(|prepared| prepared.index().clone())
        .unwrap_or_default();
    let project = source
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("missing project file name")?;
    check_names(index.records(), project)?;

    let parent = source.parent().ok_or("missing project folder")?;
    let from = open_root(parent).map_err(|e| format!("project folder: {e}"))?;
    let to = open_root(destination).map_err(|e| format!("portable folder: {e}"))?;
    let mut entries = fs::read_dir(to.at(".")).map_err(|e| format!("portable folder: {e}"))?;
    if entries.next().is_some() {
        return Err("portable folder is not empty".into());
    }

    let mut output = Output {
        root: to,
        folders: BTreeMap::new(),
        files: Vec::new(),
    };
    let mut seen = Vec::new();
    let result = index.records().try_for_each(|record| {
        output
            .copy_record(&from, record, &mut seen)
            .map_err(|e| format!("portable export of artifact '{}': {e}", record.path()))
    });
    if let Err(e) = result {
        output.discard();
        return Err(e);
    }
    Ok(output)
}

/// Refuses paths the exported project needs for itself, and paths that name
/// one another on a file system that ignores case.
fn check_names<'a>(
    records: impl Iterator<Item = &'a ArtifactRecord>,
    project: &str,
) -> Result<(), String> {
    let project = project.to_lowercase();
    // Folded spelling to (exact spelling, is a file).
    let mut names: BTreeMap<String, (&str, bool)> = BTreeMap::new();
    for record in records {
        let path = record.path();
        let first = path.split('/').next().unwrap_or(path).to_lowercase();
        if first == "assets" || first == project || first.starts_with(".tmp.session.") {
            return Err(format!(
                "artifact path '{path}' is reserved for the portable project itself"
            ));
        }
        let ends = path.match_indices('/').map(|(end, _)| (end, false));
        for (end, file) in ends.chain([(path.len(), true)]) {
            let exact = &path[..end];
            if let Some((other, other_file)) = names.insert(exact.to_lowercase(), (exact, file))
                && (other != exact || file || other_file)
            {
                return Err(format!("artifact paths '{other}' and '{exact}' collide"));
            }
        }
    }
    Ok(())
}

/// Holds an existing folder that no link leads to.
pub(super) fn open_root(path: &Path) -> io::Result<Folder> {
    let absolute = std::path::absolute(path)?;
    for ancestor in absolute.ancestors().filter(|p| p.parent().is_some()) {
        if is_link(&ancestor.symlink_metadata()?) {
            return Err(io::Error::other(format!(
                "{} is a link",
                ancestor.display()
            )));
        }
    }
    let resolved = absolute.canonicalize()?;
    Folder::open(resolved.clone(), &resolved)
}

/// Opens a regular file in `folder`, refusing links. The metadata identifies
/// the opened object.
pub(super) fn open_regular(folder: &Folder, name: &str) -> io::Result<(File, Metadata)> {
    let via = folder.at(name);
    let found = via.symlink_metadata()?;
    // Checked before opening: opening a pipe would block.
    if !found.is_file() || is_link(&found) {
        return Err(io::Error::other("not a regular file, links refused"));
    }
    let input = File::open(&via)?;
    let opened = input.metadata()?;
    if !same_object(&found, &opened) {
        return Err(io::Error::other("file changed while it was being opened"));
    }
    Ok((input, opened))
}

/// What a copy must turn out to hold.
pub(super) struct Expected<'a> {
    pub(super) bytes: u64,
    pub(super) sha256: &'a str,
    /// Reported when the file holds something else.
    pub(super) differs: &'static str,
}

fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn child(parent: &Folder, name: &str) -> io::Result<Folder> {
    Folder::open(parent.path().join(name), &parent.at(name))
}

/// The folder `dir` below `root`, or `None` for `root` itself.
fn descend(root: &Folder, dir: &str) -> io::Result<Option<Folder>> {
    let mut current = None;
    for name in dir.split('/').filter(|name| !name.is_empty()) {
        current = Some(child(current.as_ref().unwrap_or(root), name)?);
    }
    Ok(current)
}

#[derive(Debug)]
pub(crate) struct Output {
    root: Folder,
    /// Folders and files this export created, by relative path.
    folders: BTreeMap<String, Metadata>,
    files: Vec<(String, String, Metadata)>,
}

impl Output {
    /// Like [`descend`], creating missing folders. A folder or file that
    /// appeared from elsewhere is never adopted.
    fn create_folders(&mut self, dir: &str) -> io::Result<Option<Folder>> {
        let mut current: Option<Folder> = None;
        let mut relative = String::new();
        for name in dir.split('/').filter(|name| !name.is_empty()) {
            if !relative.is_empty() {
                relative.push('/');
            }
            relative.push_str(name);
            let parent = current.as_ref().unwrap_or(&self.root);
            if !self.folders.contains_key(&relative) {
                let via = parent.at(name);
                fs::create_dir(&via)?;
                self.folders
                    .insert(relative.clone(), via.symlink_metadata()?);
            }
            let next = child(parent, name)?;
            if !same_object(&self.folders[&relative], &next.path().symlink_metadata()?) {
                return Err(io::Error::other("portable folder was replaced"));
            }
            current = Some(next);
        }
        Ok(current)
    }

    fn copy_record(
        &mut self,
        from: &Folder,
        record: &ArtifactRecord,
        seen: &mut Vec<Metadata>,
    ) -> io::Result<()> {
        let (dir, name) = split(record.path());
        let held = descend(from, dir)?;
        let folder = held.as_ref().unwrap_or(from);
        let expected = Expected {
            bytes: record.bytes(),
            sha256: record.sha256(),
            differs: "differs from the artifact index",
        };
        let opened = self.copy(folder, name, dir, name, &expected)?;
        from.check()?;
        if seen.iter().any(|other| same_object(other, &opened)) {
            return Err(io::Error::other("is the same file as another artifact"));
        }
        seen.push(opened);
        Ok(())
    }

    /// Streams `name` in `folder` to `target_name` in `target_dir`, creating
    /// only new files, and returns what identified the source.
    pub(super) fn copy(
        &mut self,
        folder: &Folder,
        name: &str,
        target_dir: &str,
        target_name: &str,
        expected: &Expected<'_>,
    ) -> io::Result<Metadata> {
        let via = folder.at(name);
        let (mut input, opened) = open_regular(folder, name)?;
        let wrong = |what: &str| io::Error::other(format!("{what} {}", expected.differs));
        if opened.len() != expected.bytes {
            return Err(wrong("size"));
        }

        let target_folder = self.create_folders(target_dir)?;
        let target = target_folder.as_ref().unwrap_or(&self.root);
        let mut output = File::create_new(target.at(target_name))?;
        self.files.push((
            target_dir.into(),
            target_name.to_owned(),
            output.metadata()?,
        ));

        let mut hasher = Sha256Hasher::new();
        let mut copied = 0_u64;
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let read = match input.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            copied += read as u64;
            // A file that keeps growing must not fill the destination.
            if copied > expected.bytes {
                return Err(wrong("size"));
            }
            hasher.update(&buffer[..read]);
            output.write_all(&buffer[..read])?;
        }
        if copied != expected.bytes || hasher.finalize_hex() != expected.sha256 {
            return Err(wrong("content"));
        }
        output.sync_all()?;

        let path = folder.path().join(name);
        if !same_object(&opened, &via.symlink_metadata()?) || path.canonicalize()? != path {
            return Err(io::Error::other("file changed while it was being read"));
        }
        folder.check()?;
        target.check()?;
        Ok(opened)
    }

    pub(super) fn sync(&self) -> io::Result<()> {
        for dir in self.folders.keys() {
            if let Some(folder) = descend(&self.root, dir)? {
                folder.sync()?;
            }
        }
        self.root.sync()?;
        self.root.check()
    }

    /// Removes only what this export created and can still identify.
    pub(super) fn discard(&self) {
        let remove = |dir: &str, name: &str, created: &Metadata, is_dir: bool| {
            let Ok(held) = descend(&self.root, dir) else {
                return;
            };
            let via = held.as_ref().unwrap_or(&self.root).at(name);
            if via
                .symlink_metadata()
                .is_ok_and(|now| !is_link(&now) && same_object(created, &now))
            {
                let result = if is_dir {
                    fs::remove_dir(&via)
                } else {
                    fs::remove_file(&via)
                };
                if let Err(e) = result {
                    eprintln!("failed to clean up portable export '{dir}/{name}': {e}");
                }
            }
        };
        for (dir, name, created) in &self.files {
            remove(dir, name, created, false);
        }
        // Children sort after their parents.
        for (path, created) in self.folders.iter().rev() {
            let (dir, name) = split(path);
            remove(dir, name, created, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project_docs::artifact_index::ArtifactIndex;
    use std::path::PathBuf;

    fn scratch() -> PathBuf {
        crate::scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "portable-copy",
        )
        .canonicalize()
        .unwrap()
    }

    /// A project folder holding one indexed file.
    fn indexed(root: &Path) -> (StudioSessionData, PathBuf) {
        let folder = root.join("source");
        fs::create_dir_all(folder.join("out")).unwrap();
        fs::write(folder.join("out/a.bin"), "payload").unwrap();
        let mut index = ArtifactIndex::new();
        index.insert_file(&folder, "out://a", "out/a.bin").unwrap();
        let mut app = crate::DesktopStudioApp::new_cpu_preview();
        app.set_artifact_index(index).unwrap();
        let mut data = StudioSessionData::from_text("BSSESSION 1\n").unwrap();
        let payload = app.project_doc(artifact_index::DOC_KEY).unwrap();
        data.set_studio_doc(artifact_index::DOC_KEY, payload)
            .unwrap();
        (data, folder.join("scene.bsproject"))
    }

    #[test]
    fn a_used_destination_is_left_alone() {
        let root = scratch();
        let (data, source) = indexed(&root);
        let used = root.join("used");
        fs::create_dir_all(used.join("out")).unwrap();
        fs::write(used.join("out/a.bin"), "someone else's").unwrap();
        assert!(
            collect(&data, &source, &used)
                .unwrap_err()
                .contains("not empty")
        );
        assert!(collect(&data, &source, source.parent().unwrap()).is_err());
        assert_eq!(fs::read(used.join("out/a.bin")).unwrap(), b"someone else's");
        assert!(collect(&data, &source, &root.join("absent")).is_err());
        assert!(!root.join("absent").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_redirected_destination_receives_nothing() {
        let root = scratch();
        let (data, source) = indexed(&root);
        let real = root.join("real");
        fs::create_dir_all(real.join("inner")).unwrap();
        std::os::unix::fs::symlink(real.join("inner"), root.join("direct")).unwrap();
        std::os::unix::fs::symlink(&real, root.join("ancestor")).unwrap();
        for destination in [root.join("direct"), root.join("ancestor/inner")] {
            assert!(collect(&data, &source, &destination).is_err());
        }
        assert_eq!(fs::read_dir(real.join("inner")).unwrap().count(), 0);
        fs::remove_dir_all(root).unwrap();
    }
}
