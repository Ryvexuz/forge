//! The files of a game: a folder of levels and the assets they list.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use asset_db::catalog::resolve_uri;
use game_physics::Prepared;
use live_link::level_document::{
    Asset, AssetKind, LEVEL_DOCUMENT_HEADER, LevelDocument, ResolvedEntity, Shape,
};

use super::crew::Crew;
use super::ground::Ground;
use super::input::{INPUT_FILE, InputMap};
use super::map::{Home, Map, places};
use super::models::{Model, size_of_file};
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
    pub levels: BTreeMap<String, Result<Arc<LevelDocument>, String>>,
    /// The one to start with.
    pub first: String,
    pub input: InputMap,
    /// Models that are in memory already, by the SHA-256 of their file. They are not read again.
    /// Only for files that need no others.
    pub known: BTreeMap<String, Arc<Model>>,
    /// For games that several people play.
    pub network: NetSettings,
}

/// Everything a level needs to begin, read and checked. In a level with parts that is what is always
/// there. The rest is read when somebody comes near.
#[derive(Debug)]
pub struct LoadedLevel {
    pub name: String,
    pub document: Arc<LevelDocument>,
    /// The entities that are there at the start, in ascending order.
    pub entities: Vec<ResolvedEntity>,
    pub(super) map: Map,
    /// Source text by path.
    pub scripts: BTreeMap<String, String>,
    /// By asset name, like all of the following.
    pub models: BTreeMap<String, Arc<Model>>,
    /// Without those of the ground in a level with parts.
    pub textures: BTreeMap<String, Vec<u8>>,
    /// None in a level with parts.
    pub sounds: BTreeMap<String, Vec<u8>>,
    pub ground: Option<Ground>,
    /// Shapes to collide with that are ready for the start.
    _solids: Vec<Prepared>,
    /// What players compare to know that they have the same level, if anybody else plays.
    pub(super) fingerprint: Option<[u8; 32]>,
}

/// Where the files of a game are, for every thread that reads them.
#[derive(Debug, Default)]
pub struct Files {
    root: PathBuf,
    known: BTreeMap<String, Arc<Model>>,
}

impl Files {
    /// Reads and decodes a model of a level.
    pub fn model(&self, level: &LevelDocument, name: &str) -> Result<Model, String> {
        let asset = level.assets.get(name);
        let asset = asset.filter(|asset| asset.kind == AssetKind::Model);
        let asset = asset.ok_or("the level has no such model")?;
        let bytes = self.bytes(level, name)?;
        Model::new(bytes, |uri| self.beside(level, asset, uri))
    }

    /// Reads a file and compares it with the size and hash in the level.
    pub fn bytes(&self, level: &LevelDocument, name: &str) -> Result<Vec<u8>, String> {
        level
            .read_asset(&self.root, name)
            .map_err(|e| e.to_string())
    }

    /// Reads a file that a model names, which has to be an asset of the level too.
    fn beside(&self, level: &LevelDocument, model: &Asset, uri: &str) -> Result<Vec<u8>, String> {
        let folder = model.path.rsplit_once('/').map_or("", |(folder, _)| folder);
        let path = resolve_uri(folder, uri)
            .ok_or_else(|| format!("it points outside the project: `{uri}`"))?;
        let mut assets = level.assets.iter();
        let (name, _) = assets
            .find(|(_, asset)| asset.path == path)
            .ok_or_else(|| format!("it needs `{path}`, which is no asset of the level"))?;
        self.bytes(level, name)
    }
}

/// Everything it takes to load a level, on any thread.
#[derive(Clone, Debug)]
pub struct Loader {
    pub files: Arc<Files>,
    pub name: String,
    pub document: Arc<LevelDocument>,
    /// Whether other computers take part.
    pub linked: bool,
    /// Whether to read everything, even in a level with parts.
    pub whole: bool,
}

/// What became of a file.
enum Loaded {
    Script(String),
    Model(Arc<Model>),
    Texture(Vec<u8>),
    Sound(Vec<u8>),
    /// Read by the models that name it.
    Data,
}

impl Loader {
    /// Reads what the level needs to begin and checks each file against the size and hash in the
    /// level.
    pub fn run(&self) -> Result<LoadedLevel, String> {
        let (name, document) = (&self.name, &self.document);
        let mut entities = document
            .resolve()
            .map_err(|e| format!("level `{name}`: {e}"))?;
        let parts = document.world.parts.is_some() && !self.whole;
        let sizes = if parts { self.sizes() } else { BTreeMap::new() };
        let map = Map::new(document, &entities, |model| {
            sizes.get(model).copied().unwrap_or(0.0)
        });
        let mut first = BTreeSet::new();
        for (root, group) in map.groups() {
            let on = |layer: &String| document.world.layers.get(layer) != Some(&false);
            if group.home == Home::Always && group.layer.as_ref().is_none_or(on) {
                first.extend(map.members(document, root));
            }
        }
        if first.len() < entities.len() {
            entities.retain(|entity| first.contains(&entity.id));
            entities.shrink_to_fit();
        }

        let used: BTreeSet<&str> = (entities.iter())
            .flat_map(|entity| {
                let shape = entity.components.collider.as_ref().map(|c| &c.shape);
                let solid = match shape {
                    Some(Shape::Mesh(asset)) => Some(asset.as_str()),
                    _ => None,
                };
                let model = entity.components.model.as_ref();
                model
                    .map(|model| model.asset.as_str())
                    .into_iter()
                    .chain(solid)
            })
            .collect();
        let sky = document.world.sky.texture.as_deref();
        let wanted = |name: &str, asset: &Asset| match asset.kind {
            AssetKind::Script => true,
            AssetKind::Model => !parts || used.contains(name),
            AssetKind::Texture => !parts || sky == Some(name),
            AssetKind::Sound | AssetKind::Data => !parts,
        };
        let assets = document.assets.iter();
        let assets: Vec<_> = assets.filter(|(name, asset)| wanted(name, asset)).collect();
        let files = side_by_side(&assets, |(name, asset)| self.file(name, asset));

        let mut loaded = LoadedLevel {
            name: name.clone(),
            entities,
            map,
            scripts: BTreeMap::new(),
            models: BTreeMap::new(),
            textures: BTreeMap::new(),
            sounds: BTreeMap::new(),
            ground: document.terrain.as_ref().map(Ground::new),
            document: document.clone(),
            _solids: Vec::new(),
            fingerprint: None,
        };
        // One run shows everything that is wrong.
        let mut problems = Vec::new();
        for ((asset_name, asset), file) in assets.into_iter().zip(files) {
            let asset_name = asset_name.clone();
            match file {
                Ok(Loaded::Script(text)) => {
                    loaded.scripts.insert(asset.path.clone(), text);
                }
                Ok(Loaded::Model(model)) => {
                    loaded.models.insert(asset_name, model);
                }
                Ok(Loaded::Texture(bytes)) => {
                    loaded.textures.insert(asset_name, bytes);
                }
                Ok(Loaded::Sound(bytes)) => {
                    loaded.sounds.insert(asset_name, bytes);
                }
                Ok(Loaded::Data) => {}
                Err(problem) => problems.push(format!(
                    "level `{name}`: asset `{asset_name}` ({}): {problem}",
                    asset.path
                )),
            }
        }
        if !problems.is_empty() {
            return Err(problems.join("\n"));
        }
        loaded._solids = loaded.prepare();
        if self.linked {
            let text = document.to_text().map_err(|e| e.to_string())?;
            loaded.fingerprint = Some(foundation::sha256::sha256(text.as_bytes()));
        }
        Ok(loaded)
    }

    fn file(&self, name: &str, asset: &Asset) -> Result<Loaded, String> {
        if let Some(model) = self.files.known.get(&asset.sha256) {
            return Ok(Loaded::Model(model.clone()));
        }
        let bytes = || self.files.bytes(&self.document, name);
        Ok(match asset.kind {
            AssetKind::Script => {
                let text = String::from_utf8(bytes()?);
                Loaded::Script(text.map_err(|_| "is not UTF-8 text")?)
            }
            AssetKind::Model => Loaded::Model(Arc::new(self.files.model(&self.document, name)?)),
            AssetKind::Texture => Loaded::Texture(bytes()?),
            AssetKind::Sound => Loaded::Sound(bytes()?),
            AssetKind::Data => bytes().map(|_| Loaded::Data)?,
        })
    }

    /// How large the models are, to know which entities are larger than a part of the world.
    fn sizes(&self) -> BTreeMap<&str, f32> {
        let assets = self.document.assets.iter();
        let models: Vec<_> = assets
            .filter(|(_, asset)| asset.kind == AssetKind::Model)
            .collect();
        let sizes = side_by_side(&models, |(_, asset)| {
            // A file that cannot be read is reported when it is needed.
            size_of_file(&self.files.root.join(&asset.path)).unwrap_or(0.0)
        });
        let names = models.into_iter().map(|(name, _)| name.as_str());
        names.zip(sizes).collect()
    }
}

impl LoadedLevel {
    /// Builds the shapes of models that something collides with from the start.
    fn prepare(&self) -> Vec<Prepared> {
        let places = places(&self.entities.iter().collect::<Vec<_>>());
        let mut wanted = BTreeMap::new();
        for entity in &self.entities {
            let shape = entity.components.collider.as_ref().map(|c| &c.shape);
            if let (Some(Shape::Mesh(asset)), Some(at)) = (shape, places.get(&entity.id))
                && let Some(model) = self.models.get(asset)
            {
                let scale = at.scale;
                wanted.insert((asset, scale.to_array().map(f32::to_bits)), (model, scale));
            }
        }
        let wanted: Vec<_> = wanted.into_values().collect();
        let made = side_by_side(&wanted, |(model, scale)| model.solid.prepare(*scale));
        // What does not work is reported for the entity that needs it.
        made.into_iter().flatten().collect()
    }
}

/// Does something with every item, on several threads if there are several items.
fn side_by_side<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = Crew::default().size().min(items.len());
    if threads < 2 {
        return items.iter().map(work).collect();
    }
    let next = AtomicUsize::new(0);
    let turn = || {
        let mut done = Vec::new();
        while let index = next.fetch_add(1, Ordering::Relaxed)
            && let Some(item) = items.get(index)
        {
            done.push((index, work(item)));
        }
        done
    };
    let mut done: Vec<(usize, R)> = std::thread::scope(|scope| {
        let others: Vec<_> = (1..threads).map(|_| scope.spawn(turn)).collect();
        let mut done = turn();
        for other in others {
            match other.join() {
                Ok(more) => done.extend(more),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        done
    });
    done.sort_unstable_by_key(|(index, _)| *index);
    done.into_iter().map(|(_, result)| result).collect()
}

impl Project {
    /// Opens the game that a level belongs to. The project folder is the one around the folder
    /// `levels`, or the level's own folder if it is called something else.
    pub fn open(level: &Path) -> Result<Self, String> {
        let level = level
            .canonicalize()
            .map_err(|e| format!("{}: {e}", level.display()))?;
        let project = Self::around(&level)?;
        if project.levels.contains_key(&project.first) {
            return Ok(project);
        }
        Err(format!(
            "{}: this is not a version 2 level with the ending .bslevel",
            level.display()
        ))
    }

    /// Like [`Project::open`], but with `document` instead of what the file says, for an editor
    /// with changes that are not saved. The file does not have to exist, its folder does.
    pub fn with_document(level: &Path, document: LevelDocument) -> Result<Self, String> {
        let mut project = Self::around(level)?;
        let checked = quick_check(&document, &project.root).map(|()| Arc::new(document));
        project.levels.insert(project.first.clone(), checked);
        Ok(project)
    }

    /// The project folder of a level.
    pub fn root_of(level: &Path) -> &Path {
        let folder = level.parent().unwrap_or(Path::new(""));
        match folder.parent() {
            Some(outer) if folder.file_name().is_some_and(|name| name == "levels") => outer,
            _ => folder,
        }
    }

    /// What is in the folder of `level`.
    fn around(level: &Path) -> Result<Self, String> {
        let shown =
            |path: &Path, error: &dyn std::fmt::Display| format!("{}: {error}", path.display());
        let first = stem(level).ok_or_else(|| shown(level, &"the file name is not text"))?;
        let folder = level.parent().unwrap_or(Path::new("/")).to_path_buf();
        let root = Self::root_of(level).to_path_buf();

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
                Ok(Arc::new(document))
            });
            levels.insert(name, document);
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
            known: BTreeMap::new(),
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

    pub fn document(&self, name: &str) -> Result<&Arc<LevelDocument>, String> {
        let level = self.levels.get(name);
        let level = level.ok_or_else(|| format!("there is no level `{name}`"))?;
        level.as_ref().map_err(Clone::clone)
    }

    /// The files, for other threads.
    pub fn files(&self) -> Files {
        Files {
            root: self.root.clone(),
            known: self.known.clone(),
        }
    }

    pub fn loader(&self, name: &str, files: Arc<Files>, linked: bool) -> Result<Loader, String> {
        Ok(Loader {
            files,
            name: name.to_owned(),
            document: self.document(name)?.clone(),
            linked,
            whole: false,
        })
    }

    /// Reads and checks everything that a level can ever need.
    pub fn check(&self, name: &str) -> Result<(), String> {
        let loader = self.loader(name, Arc::new(self.files()), false)?;
        let whole = Loader {
            whole: true,
            ..loader
        };
        whole.run().map(|_| ())
    }

    /// Reads what a level needs to begin and checks each file against the size and hash in the
    /// level.
    pub fn load(&self, name: &str) -> Result<LoadedLevel, String> {
        self.loader(name, Arc::new(self.files()), false)?.run()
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
