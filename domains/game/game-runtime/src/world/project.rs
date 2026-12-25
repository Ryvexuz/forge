//! The files of a game: a folder of levels and the assets they list.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use animation_core::graph::AnimGraph;
use animation_core::graph_def::GraphDef;
use asset_db::catalog::resolve_uri;
use live_link::level_document::{
    Animation, Asset, AssetKind, Components, LEVEL_DOCUMENT_HEADER, LevelDocument, ResolvedEntity,
};

use super::bank::{LevelSoundBanks, SoundBank};
use super::effects::LoadedEffect;
use super::ground::Ground;
use super::input::{INPUT_FILE, InputMap};
use super::models::{Model, Rig};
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
    /// Models that are in memory already, by the SHA-256 of their file. They are not read again.
    /// Only for files that need no others.
    pub known: BTreeMap<String, Arc<Model>>,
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
    pub models: BTreeMap<String, Arc<Model>>,
    pub textures: BTreeMap<String, Vec<u8>>,
    pub sounds: BTreeMap<String, Vec<u8>>,
    pub fonts: BTreeMap<String, Arc<[u8]>>,
    /// Sound banks parsed and checked against the level's sound assets.
    pub banks: LevelSoundBanks,
    pub effects: BTreeMap<String, Arc<LoadedEffect>>,
    pub ground: Option<Ground>,
    /// Animation graphs, made ready for the models they are used with, and those models with the
    /// clips of the graph. By asset names, the graph first.
    pub graphs: BTreeMap<(String, String), (Arc<Rig>, Arc<AnimGraph>)>,
}

/// The model and the graph of components that have both.
fn graph_of(parts: &Components) -> Option<(&str, &str)> {
    let model = parts.model.as_ref()?;
    match &model.animation {
        Some(Animation::Graph(graph)) => Some((graph, &model.asset)),
        _ => None,
    }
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
        let checked = quick_check(&document, &project.root).map(|()| document);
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
                Ok(document)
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
            fonts: BTreeMap::new(),
            banks: LevelSoundBanks::default(),
            effects: BTreeMap::new(),
            ground: document.terrain.as_ref().map(Ground::new),
            graphs: BTreeMap::new(),
            document,
        };
        let mut graphs = BTreeMap::new();
        let mut parsed_banks = BTreeMap::new();
        let document = &loaded.document;
        // One run shows everything that is wrong.
        let mut problems = Vec::new();
        for (asset_name, asset) in &document.assets {
            if let Some(model) = self.known.get(&asset.sha256) {
                loaded.models.insert(asset_name.clone(), model.clone());
                continue;
            }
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
                        let model = Model::new(bytes, |uri| self.beside(document, asset, uri))?;
                        loaded.models.insert(asset_name, Arc::new(model));
                    }
                    AssetKind::Animation => {
                        let text = String::from_utf8(bytes);
                        let text = text.map_err(|_| "is not UTF-8 text".to_owned())?;
                        let graph = GraphDef::from_json(&text).map_err(|e| e.to_string())?;
                        graphs.insert(asset_name, graph);
                    }
                    AssetKind::Effect => {
                        let picture = |file: &str| {
                            let (name, picture) = neighbour(document, asset, file)?;
                            match picture.kind {
                                AssetKind::Texture => Ok(name.clone()),
                                _ => Err(format!("`{file}` is no picture")),
                            }
                        };
                        let effect = LoadedEffect::new(bytes, picture)?;
                        loaded.effects.insert(asset_name, Arc::new(effect));
                    }
                    AssetKind::Texture => {
                        loaded.textures.insert(asset_name, bytes);
                    }
                    AssetKind::Font => {
                        loaded.fonts.insert(asset_name, bytes.into());
                    }
                    AssetKind::Sound => {
                        loaded.sounds.insert(asset_name, bytes);
                    }
                    AssetKind::SoundBank => {
                        let text = String::from_utf8(bytes);
                        let text = text.map_err(|_| "is not UTF-8 text".to_owned())?;
                        let bank = SoundBank::from_json(&text, asset, document)?;
                        parsed_banks.insert(asset_name, Arc::new(bank));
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
        match LevelSoundBanks::merge(parsed_banks) {
            Ok(merged) => loaded.banks = merged,
            Err(error) => problems.push(format!("level `{name}`: {error}")),
        }
        let nodes = document
            .prefabs
            .values()
            .flat_map(|prefab| prefab.nodes.values());
        let all = (loaded.entities.iter().map(|entity| &entity.components))
            .chain(nodes.map(|node| &node.components));
        for parts in all.clone() {
            let Some(sound) = &parts.sound else {
                continue;
            };
            if let Some(event) = &sound.event {
                if let Some(bank) = loaded.banks.banks.get(&sound.asset)
                    && !bank.events.events.contains_key(event)
                {
                    problems.push(format!(
                        "level `{name}`: sound bank `{}` has no event `{event}`",
                        sound.asset
                    ));
                }
            } else if !loaded.sounds.contains_key(&sound.asset)
                && !loaded.banks.has_event(&sound.asset)
            {
                problems.push(format!(
                    "level `{name}`: sound `{}` is neither a sound asset nor an event in any sound bank",
                    sound.asset
                ));
            }
        }
        for (graph, model) in all.filter_map(graph_of).collect::<BTreeSet<_>>() {
            // What is not there has been said already.
            let (Some(def), Some(on)) = (graphs.get(graph), loaded.models.get(model)) else {
                continue;
            };
            let ready = match &on.rig {
                Some(rig) => rig
                    .with_clips_of(def, |file| {
                        self.figure(document, graph, file, &loaded.models)
                    })
                    .and_then(|rig| {
                        let ready = rig.compile(def)?;
                        Ok((Arc::new(rig), ready))
                    }),
                None => Err("nothing in the model can move".to_owned()),
            };
            match ready {
                Ok(ready) => {
                    let key = (graph.to_owned(), model.to_owned());
                    loaded.graphs.insert(key, ready);
                }
                Err(error) => problems.push(format!(
                    "level `{name}`: animation graph `{graph}` on model `{model}`: {error}"
                )),
            }
        }
        if problems.is_empty() {
            Ok(loaded)
        } else {
            Err(problems.join("\n"))
        }
    }

    /// What moves in a file that the graph `graph` takes clips from.
    fn figure(
        &self,
        level: &LevelDocument,
        graph: &str,
        file: &str,
        models: &BTreeMap<String, Arc<Model>>,
    ) -> Result<Arc<Rig>, String> {
        let graph = level.assets.get(graph);
        let graph = graph.ok_or_else(|| "it is no asset of the level".to_owned())?;
        let (name, _) = neighbour(level, graph, file)?;
        let model = models.get(name);
        let model = model.ok_or_else(|| format!("`{file}` is no model in the level"))?;
        let rig = model.rig.clone();
        rig.ok_or_else(|| format!("nothing in `{file}` moves"))
    }

    /// Reads a file that a model names, which has to be an asset of the level too.
    fn beside(&self, level: &LevelDocument, model: &Asset, uri: &str) -> Result<Vec<u8>, String> {
        let (name, _) = neighbour(level, model, uri)?;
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

/// The asset that another one names by its path from there.
fn neighbour<'a>(
    level: &'a LevelDocument,
    asset: &Asset,
    file: &str,
) -> Result<(&'a String, &'a Asset), String> {
    let folder = asset.path.rsplit_once('/').map_or("", |(folder, _)| folder);
    let path = resolve_uri(folder, file)
        .ok_or_else(|| format!("it points outside the project: `{file}`"))?;
    let mut assets = level.assets.iter();
    assets
        .find(|(_, asset)| asset.path == path)
        .ok_or_else(|| format!("it needs `{path}`, which is no asset of the level"))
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
