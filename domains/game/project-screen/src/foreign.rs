//! Models in formats of other programs become GLB files on their way into the project.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use asset_db::catalog::{Additions, NewVersion, Origin, plain_path};
use model_import::{Options, convert, is_gltf, one_file, reads, turned};

/// Folders within folders that are looked into. No real one goes this deep.
const DEEP: u32 = 32;

/// What to bring in, once every model is one that levels can use.
pub struct Translated {
    pub paths: Vec<PathBuf>,
    /// What is different from before, by the name of the file.
    pub notes: Vec<(String, String)>,
    refused: Vec<(String, String)>,
    /// Folders of new files, and what they stand for.
    stands_for: Vec<(PathBuf, PathBuf)>,
    /// What each new file was made from, as it was before.
    origins: HashMap<PathBuf, Origin>,
    scratch: Option<Scratch>,
}

/// A folder for new files, which goes away with this.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        // What stays is in the folder for temporary files, which the system tidies up.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Translated {
    /// Keep the result until the files are in the project.
    pub fn new(paths: &[PathBuf]) -> Self {
        let mut out = Self {
            paths: Vec::new(),
            notes: Vec::new(),
            refused: Vec::new(),
            stands_for: Vec::new(),
            origins: HashMap::new(),
            scratch: None,
        };
        for path in paths {
            let new = if path.is_dir() {
                match has_models(path, 0) {
                    true => out
                        .room(path)
                        .and_then(|room| out.folder(path, &room, 0).map(|()| room)),
                    false => Ok(path.clone()),
                }
            } else if reads(path) {
                let room = out.room(path);
                room.and_then(|room| out.model(path, &room.with_extension("glb")))
            } else if let Some(glb) = faced(path) {
                let room = out.room(path);
                room.and_then(|room| out.figure(path, &room.with_extension("glb"), &glb))
            } else {
                Ok(path.clone())
            };
            match new {
                Ok(new) => out.paths.push(new),
                Err(reason) => out.refused.push((path.display().to_string(), reason)),
            }
        }
        out
    }

    /// Where the new version of `path` goes, in a folder of its own.
    fn room(&mut self, path: &Path) -> Result<PathBuf, String> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        if self.scratch.is_none() {
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = format!("broadsword-models-{}-{number}", std::process::id());
            let folder = std::env::temp_dir().join(name);
            std::fs::create_dir(&folder).map_err(|error| error.to_string())?;
            // The paths that come back have no links in them.
            let folder = plain_path(&folder.canonicalize().unwrap_or(folder));
            self.scratch = Some(Scratch(folder));
        }
        let scratch = self
            .scratch
            .as_ref()
            .map(|it| it.0.clone())
            .unwrap_or_default();
        let room = scratch.join(self.stands_for.len().to_string());
        std::fs::create_dir(&room).map_err(|error| error.to_string())?;
        let name = path.file_name().ok_or("it has no name")?;
        let above = path.parent().map(Path::to_owned).unwrap_or_default();
        self.stands_for.push((room.clone(), above));
        Ok(room.join(name))
    }

    fn model(&mut self, from: &Path, to: &Path) -> Result<PathBuf, String> {
        let origin = Origin::of(from).map_err(|error| error.to_string())?;
        let made = convert(from, &Options::default())?;
        self.put(to, &made.glb, origin, made.notes)
    }

    /// A glTF file that was turned.
    fn figure(&mut self, from: &Path, to: &Path, glb: &[u8]) -> Result<PathBuf, String> {
        let origin = Origin::of(from).map_err(|error| error.to_string())?;
        self.put(to, glb, origin, vec![TURNED.to_owned()])
    }

    fn put(
        &mut self,
        to: &Path,
        glb: &[u8],
        origin: Origin,
        notes: Vec<String>,
    ) -> Result<PathBuf, String> {
        std::fs::write(to, glb).map_err(|error| error.to_string())?;
        self.origins.insert(to.to_owned(), origin);
        let name = to
            .file_name()
            .map(|it| it.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.notes
            .extend(notes.into_iter().map(|note| (name.clone(), note)));
        Ok(to.to_owned())
    }

    /// The same folder again, with new models in the place of the others.
    fn folder(&mut self, from: &Path, to: &Path, deep: u32) -> Result<(), String> {
        std::fs::create_dir(to).map_err(|error| error.to_string())?;
        for path in inside(from) {
            let Some(name) = path.file_name() else {
                continue;
            };
            let new = to.join(name);
            if path.is_dir() {
                if deep < DEEP {
                    self.folder(&path, &new, deep + 1)?;
                }
            } else if let Some(way) = Way::of(&path) {
                let mut free = new.with_extension("glb");
                let stem = path
                    .file_stem()
                    .map(|it| it.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let mut number = 2;
                // The folder may have the same model as a GLB, too.
                let taken = |free: &Path| {
                    let there = path.with_file_name(free.file_name().unwrap_or_default());
                    free.exists() || there != path && there.exists()
                };
                while taken(&free) {
                    free = to.join(format!("{stem} {number}.glb"));
                    number += 1;
                }
                let made = match way {
                    Way::Turned(glb) => self.figure(&path, &free, &glb),
                    Way::Converted => self.model(&path, &free),
                };
                if let Err(reason) = made {
                    self.refused.push((path.display().to_string(), reason));
                }
            } else {
                let problem = |error| format!("{}: {error}", path.display());
                let origin = Origin::of(&path).map_err(problem)?;
                if std::fs::hard_link(&path, &new).is_err() {
                    std::fs::copy(&path, &new).map_err(problem)?;
                }
                self.origins.insert(new, origin);
            }
        }
        Ok(())
    }

    /// Adds to a plan what did not work, and names the files that people know in it.
    pub fn tell(&mut self, plan: &mut Additions) {
        plan.made_from(|new| {
            let mut origin = self.origins.get(new)?.clone();
            // The way to it goes without links, like that to the project.
            origin.path = plain_path(&origin.path.canonicalize().ok()?);
            Some(origin)
        });
        for (shown, _) in plan.skipped.iter_mut().chain(&mut plan.same) {
            for (room, above) in &self.stands_for {
                if let Ok(rest) = Path::new(shown.as_str()).strip_prefix(room) {
                    *shown = above.join(rest).display().to_string();
                    break;
                }
            }
        }
        plan.skipped.append(&mut self.refused);
    }
}

/// What people read about a glTF file that is not what it was.
const TURNED: &str = "the figure was turned to look towards -Z, as those of the engine do";

/// A glTF file with its figure turned, if it has one that looks another way. What is wrong with a file is told by
/// those who look at all of them.
fn faced(path: &Path) -> Option<Vec<u8>> {
    is_gltf(path).then(|| turned(path).ok().flatten()).flatten()
}

/// How a model of a folder becomes another file. Most stay as they are.
enum Way {
    Converted,
    Turned(Vec<u8>),
}

impl Way {
    fn of(path: &Path) -> Option<Self> {
        if reads(path) {
            return Some(Self::Converted);
        }
        faced(path).map(Self::Turned)
    }
}

fn is_glb(path: &Path) -> bool {
    let ending = path.extension();
    ending.is_some_and(|it| it.eq_ignore_ascii_case("glb"))
}

/// What a file of the project would be if it came now, and what is different from the original.
pub fn again(path: &str, origin: &Origin) -> Result<(NewVersion, Vec<String>), String> {
    let new = Origin::of(&origin.path).map_err(|error| error.to_string())?;
    let (data, notes) = if reads(&origin.path) {
        let made = convert(&origin.path, &Options::default())?;
        (made.glb, made.notes)
    } else if let Some(glb) = faced(&origin.path) {
        (glb, vec![TURNED.to_owned()])
    } else if is_gltf(&origin.path) && !is_glb(&origin.path) && is_glb(Path::new(path)) {
        // It was turned before.
        (one_file(&origin.path)?, Vec::new())
    } else {
        let data = std::fs::read(&origin.path).map_err(|error| error.to_string())?;
        (data, Vec::new())
    };
    let version = NewVersion {
        path: path.to_owned(),
        data,
        origin: new,
    };
    Ok((version, notes))
}

fn inside(folder: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    // Links could lead anywhere, also back up.
    let own = entries.filter(|entry| entry.file_type().is_ok_and(|kind| !kind.is_symlink()));
    let mut paths: Vec<PathBuf> = own.map(|entry| entry.path()).collect();
    paths.sort();
    paths
}

fn has_models(folder: &Path, deep: u32) -> bool {
    inside(folder).iter().any(|path| match path.is_dir() {
        true => deep < DEEP && has_models(path, deep + 1),
        false => reads(path) || is_gltf(path),
    })
}
