//! The files of a game: a folder of levels and the assets they list.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use live_link::level_document::{AssetKind, LEVEL_DOCUMENT_HEADER, LevelDocument, ResolvedEntity};

use super::ground::Ground;
use super::input::{INPUT_FILE, InputMap};
use super::models::Model;
use super::net::{NETWORK_FILE, NetSettings};

/// Whether a file says that it is a level this module plays.
pub fn is_level(path: &Path) -> bool {
    use std::io::Read as _;
    let mut start = [0; LEVEL_DOCUMENT_HEADER.len() + 1];
    let read = std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut start));
    read.is_ok()
        && start.starts_with(LEVEL_DOCUMENT_HEADER.as_bytes())
        && matches!(start.last(), Some(b'\n' | b'\r' | b' '))
}

#[derive(Debug)]
pub struct Project {
    /// What the paths of assets start from.
    pub root: PathBuf,
    /// Where the levels are.
    pub folder: PathBuf,
    /// By file name without the ending. A level that cannot be played is there with the reason, so
    /// that one broken file does not keep the others from being tried.
    pub levels: BTreeMap<String, Result<LevelDocument, String>>,
    /// The one to start with.
    pub first: String,
    pub input: InputMap,
    /// For games that several people play.
    pub network: NetSettings,
}

/// Everything a level needs, read and checked.
#[derive(Debug)]
pub struct LoadedLevel {
    pub name: String,
    pub document: LevelDocument,
    pub entities: Vec<ResolvedEntity>,
    /// Source text by path.
    pub scripts: BTreeMap<String, String>,
    /// By asset name, like all of the following.
    pub models: BTreeMap<String, Model>,
    pub textures: BTreeMap<String, Vec<u8>>,
    pub sounds: BTreeMap<String, Vec<u8>>,
    pub ground: Option<Ground>,
}

impl Project {
    /// Opens the game that a level belongs to. The project folder is the one around the folder
    /// `levels`, or the level's own folder if it is called something else.
    pub fn open(level: &Path) -> Result<Self, String> {
        let shown =
            |path: &Path, error: &dyn std::fmt::Display| format!("{}: {error}", path.display());
        let level = level.canonicalize().map_err(|e| shown(level, &e))?;
        let first = stem(&level).ok_or_else(|| shown(&level, &"the file name is not text"))?;
        let folder = level.parent().unwrap_or(Path::new("/")).to_path_buf();
        let root = match folder.parent() {
            Some(outer) if folder.file_name().is_some_and(|name| name == "levels") => outer,
            _ => &folder,
        };
        let root = root.to_path_buf();

        let mut levels = BTreeMap::new();
        for entry in std::fs::read_dir(&folder).map_err(|e| shown(&folder, &e))? {
            let path = entry.map_err(|e| shown(&folder, &e))?.path();
            let named = path.extension().is_some_and(|ending| ending == "bslevel");
            let Some(name) = stem(&path).filter(|_| named && is_level(&path)) else {
                continue;
            };
            let document = LevelDocument::load_from_path(&path).map_err(|e| shown(&path, &e));
            let document = document.and_then(|document| {
                quick_check(&document, &root).map_err(|e| shown(&path, &e))?;
                Ok(document)
            });
            levels.insert(name, document);
        }
        if !levels.contains_key(&first) {
            return Err(shown(
                &level,
                &"this is not a version 2 level with the ending .bslevel",
            ));
        }

        let mut input = InputMap::default();
        let file = folder.join(INPUT_FILE);
        match std::fs::read_to_string(&file) {
            Ok(text) => input.apply(&text).map_err(|e| shown(&file, &e))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(shown(&file, &error)),
        }
        let file = folder.join(NETWORK_FILE);
        let network = match std::fs::read_to_string(&file) {
            Ok(text) => NetSettings::parse(&text).map_err(|e| shown(&file, &e))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => NetSettings::default(),
            Err(error) => return Err(shown(&file, &error)),
        };
        Ok(Self {
            root,
            folder,
            levels,
            first,
            input,
            network,
        })
    }

    /// A name for the game, from its folder.
    pub fn name(&self) -> String {
        let name = self.root.file_name().unwrap_or_default().to_string_lossy();
        let plain = |c: char| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        };
        let name: String = name.chars().map(plain).take(64).collect();
        if name.is_empty() {
            "game".to_owned()
        } else {
            name
        }
    }

    pub fn document(&self, name: &str) -> Result<&LevelDocument, String> {
        let level = self.levels.get(name);
        let level = level.ok_or_else(|| format!("there is no level `{name}`"))?;
        level.as_ref().map_err(Clone::clone)
    }

    /// Reads a level's assets and checks each against the size and hash in the level.
    pub fn load(&self, name: &str) -> Result<LoadedLevel, String> {
        let document = self.document(name)?.clone();
        let mut loaded = LoadedLevel {
            name: name.to_owned(),
            entities: document
                .resolve()
                .map_err(|e| format!("level `{name}`: {e}"))?,
            scripts: BTreeMap::new(),
            models: BTreeMap::new(),
            textures: BTreeMap::new(),
            sounds: BTreeMap::new(),
            ground: document.terrain.as_ref().map(Ground::new),
            document,
        };
        let document = &loaded.document;
        // One run shows everything that is wrong.
        let mut problems = Vec::new();
        for (asset_name, asset) in &document.assets {
            let result = document
                .read_asset(&self.root, asset_name)
                .map_err(|e| e.to_string());
            let result = result.and_then(|bytes| {
                let asset_name = asset_name.clone();
                match asset.kind {
                    AssetKind::Script => {
                        let text = String::from_utf8(bytes);
                        let text = text.map_err(|_| "is not UTF-8 text".to_owned())?;
                        loaded.scripts.insert(asset.path.clone(), text);
                    }
                    AssetKind::Model => {
                        let model =
                            Model::new(bytes, |uri| self.beside(document, &asset.path, uri))?;
                        loaded.models.insert(asset_name, model);
                    }
                    AssetKind::Texture => {
                        loaded.textures.insert(asset_name, bytes);
                    }
                    AssetKind::Sound => {
                        loaded.sounds.insert(asset_name, bytes);
                    }
                    // Read by the models that name them.
                    AssetKind::Data => {}
                }
                Ok(())
            });
            if let Err(problem) = result {
                problems.push(format!(
                    "level `{name}`: asset `{asset_name}` ({}): {problem}",
                    asset.path
                ));
            }
        }
        if problems.is_empty() {
            Ok(loaded)
        } else {
            Err(problems.join("\n"))
        }
    }

    /// Reads a file that a model names, which has to be an asset of the level too.
    fn beside(&self, level: &LevelDocument, model: &str, uri: &str) -> Result<Vec<u8>, String> {
        let folder = model.rsplit_once('/').map_or("", |(folder, _)| folder);
        let path = if folder.is_empty() {
            uri.to_owned()
        } else {
            format!("{folder}/{uri}")
        };
        let mut assets = level.assets.iter();
        let (name, _) = assets
            .find(|(_, asset)| asset.path == path)
            .ok_or_else(|| format!("it needs `{path}`, which is no asset of the level"))?;
        level
            .read_asset(&self.root, name)
            .map_err(|e| e.to_string())
    }

    /// Every asset file of every level, by path.
    pub fn asset_paths(&self) -> Result<BTreeSet<String>, String> {
        let mut paths = BTreeSet::new();
        for name in self.levels.keys() {
            let assets = self.document(name)?.assets.values();
            paths.extend(assets.map(|asset| asset.path.clone()));
        }
        Ok(paths)
    }
}

fn stem(path: &Path) -> Option<String> {
    path.file_stem()?.to_str().map(str::to_owned)
}

/// Finds missing files and files of another size without reading them all, so that a game does not
/// fail in its third level. The hashes are checked when a level starts.
fn quick_check(level: &LevelDocument, root: &Path) -> Result<(), String> {
    let problems = level.assets.iter().filter_map(|(name, asset)| {
        let problem = match std::fs::metadata(root.join(&asset.path)) {
            Ok(found) if found.len() == asset.bytes => return None,
            Ok(found) => format!(
                "has {} bytes, the level expects {}",
                found.len(),
                asset.bytes
            ),
            Err(error) => error.to_string(),
        };
        Some(format!("asset `{name}` ({}): {problem}", asset.path))
    });
    let problems: Vec<_> = problems.collect();
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("\n"))
    }
}
