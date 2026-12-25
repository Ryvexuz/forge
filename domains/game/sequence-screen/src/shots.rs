//! Sequences that others show as shots, read from their files.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use sequence::{FileUse, Sequence, SequenceDef};

#[derive(Debug)]
struct Known {
    changed: Option<SystemTime>,
    made: Result<Arc<Sequence>, String>,
    /// The files that are in it.
    inside: Vec<PathBuf>,
}

/// The files that were read. A file is read again when it changed.
#[derive(Debug, Default)]
pub struct Shots {
    /// The folder of the project.
    root: PathBuf,
    known: BTreeMap<PathBuf, Known>,
}

fn changed(file: &Path) -> Option<SystemTime> {
    file.metadata().ok()?.modified().ok()
}

/// `folder/name` without `..` in it, so that every file has one name.
fn place(folder: &Path, name: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for part in folder.join(name).components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            part => out.push(part),
        }
    }
    out
}

impl Shots {
    pub fn new(root: &Path) -> Self {
        Self {
            root: place(Path::new(""), &root.to_string_lossy()),
            known: BTreeMap::new(),
        }
    }

    /// Makes a sequence that is in `file` with all its shots. Its clips and sounds are named by
    /// their paths in the project then.
    pub fn make(&mut self, file: &Path, def: SequenceDef) -> Result<Sequence, String> {
        self.with_shots(
            def,
            &mut vec![place(Path::new(""), &file.to_string_lossy())],
        )
    }

    fn with_shots(
        &mut self,
        mut def: SequenceDef,
        around: &mut Vec<PathBuf>,
    ) -> Result<Sequence, String> {
        let folder = around.last().and_then(|file| file.parent());
        let folder = folder.unwrap_or(Path::new("")).to_path_buf();
        // Whoever plays it does not have to know which shot names a file.
        def.files_mut(&mut |what, file| {
            if what != FileUse::Sequence {
                let whole = place(&folder, file);
                if let Ok(path) = whole.strip_prefix(&self.root) {
                    *file = path.to_string_lossy().replace('\\', "/");
                }
            }
            Ok(())
        })?;
        Sequence::new(def, |name| self.get(&place(&folder, name), around))
    }

    fn get(&mut self, file: &Path, around: &mut Vec<PathBuf>) -> Result<Arc<Sequence>, String> {
        if around.iter().any(|outer| outer == file) {
            return Err("it is in itself".to_owned());
        }
        if let Some(known) = self.known.get(file)
            // Something in it may be what is asked for from outside.
            && !known.inside.iter().any(|inner| around.contains(inner))
        {
            return known.made.clone();
        }
        let now = changed(file);
        let before = around.len();
        around.push(file.to_path_buf());
        let made = std::fs::read_to_string(file)
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => "there is no such file".to_owned(),
                _ => e.to_string(),
            })
            .and_then(|text| SequenceDef::from_json(&text))
            .and_then(|def| self.with_shots(def, around))
            .map(Arc::new);
        around.truncate(before);
        let mut inside = Vec::new();
        if let Ok(sequence) = &made {
            let folder = file.parent().unwrap_or(Path::new(""));
            for shot in &sequence.def().shots {
                let shot = place(folder, &shot.sequence);
                if let Some(known) = self.known.get(&shot) {
                    inside.extend(known.inside.iter().cloned());
                }
                inside.push(shot);
            }
        }
        let known = Known {
            changed: now,
            made: made.clone(),
            inside,
        };
        self.known.insert(file.to_path_buf(), known);
        made
    }

    /// The length of a sequence that a film in `folder` names, once it was
    /// read.
    pub fn length(&self, folder: &Path, name: &str) -> Option<f64> {
        let known = self.known.get(&place(folder, name))?;
        known.made.as_ref().ok().map(|made| made.length())
    }

    /// Forgets files that changed, and those that show them. Says whether there
    /// were any.
    pub fn refresh(&mut self) -> bool {
        let old: Vec<PathBuf> = (self.known.iter())
            .filter(|(file, known)| changed(file) != known.changed)
            .map(|(file, _)| file.clone())
            .collect();
        self.known.retain(|file, known| {
            !old.iter()
                .any(|old| old == file || known.inside.contains(old))
        });
        !old.is_empty()
    }
}
