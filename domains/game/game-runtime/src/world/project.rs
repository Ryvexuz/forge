//! The files of a game: a folder of levels and the assets they list.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use animation_core::graph_def::GraphDef;
use asset_db::catalog::resolve_uri;
use foundation::file_bytes::FileBytes;
use game_physics::Prepared;
use game_ui::{FileUse, ScreenDef};
use live_link::land::Land;
use live_link::level_document::{
    Animation, Asset, AssetKind, Components, LEVEL_DOCUMENT_HEADER, LevelDocument, ResolvedEntity,
    Shape,
};
use materials::{FileUse as MaterialUse, MaterialFile};
use minds::{MindDef, Plan};
use sequence::{FileUse as SceneFile, Sequence, SequenceDef};
use threads::Pool;

use super::assets::Need;
use super::bank::{LevelSoundBanks, SoundBank};
use super::breaking::cook;
use super::decals::LoadedDecal;
use super::effects::LoadedEffect;
use super::ground::Ground;
use super::input::{INPUT_FILE, InputMap};
use super::laid::{Laid, copies_have_paths, has_paths, lay};
use super::languages::{Instead, Languages, inside};
use super::look::{materials_named, names_of};
use super::map::{Home, Map, places};
use super::materials::LoadedMaterial;
use super::models::{Model, ReadyGraph, size_of_file};
use super::net::{NETWORK_FILE, NetSettings};
use super::screen::picture_size;
use super::stream::{copy_of, needs_of};

/// Whether a file says that it is a level this module plays.
pub fn is_level(path: &Path) -> bool {
    use std::io::Read as _;
    let mut start = [0; LEVEL_DOCUMENT_HEADER.len() + 1];
    let read = std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut start));
    read.is_ok()
        && start.starts_with(LEVEL_DOCUMENT_HEADER.as_bytes())
        && matches!(start.last(), Some(b'\n' | b'\r' | b' '))
}

#[derive(Clone, Debug)]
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
    pub languages: Languages,
}

/// Everything a level needs to begin, read and checked. In a level with parts that is what is always
/// there. The rest is read when somebody comes near.
#[derive(Clone, Debug)]
pub struct LoadedLevel {
    pub name: String,
    /// The level, with what its paths put into it.
    pub document: Arc<LevelDocument>,
    /// Models of it that have no file.
    pub(super) laid: Arc<Laid>,
    /// The entities that are there at the start, in ascending order.
    pub entities: Vec<ResolvedEntity>,
    pub(super) map: Map,
    /// Source text by path.
    pub scripts: BTreeMap<String, String>,
    /// By asset name, like all of the following.
    pub models: BTreeMap<String, Arc<Model>>,
    /// In a level with parts only those of the sky, of effects, of decals and of materials.
    pub textures: BTreeMap<String, FileBytes>,
    /// None in a level with parts.
    pub sounds: BTreeMap<String, Arc<[u8]>>,
    pub fonts: BTreeMap<String, Arc<[u8]>>,
    /// Sound banks parsed and checked against the level's sound assets.
    pub banks: LevelSoundBanks,
    pub effects: BTreeMap<String, Arc<LoadedEffect>>,
    pub decals: BTreeMap<String, Arc<LoadedDecal>>,
    /// As in the files, with paths from the project folder, until all of them are there.
    material_files: BTreeMap<String, MaterialFile>,
    pub materials: BTreeMap<String, Arc<LoadedMaterial>>,
    /// What characters do and when, as in the files until all of them are there.
    pub(super) mind_files: BTreeMap<String, MindDef>,
    pub minds: BTreeMap<String, Arc<Plan>>,
    /// Menus and displays that were made in an editor. They name files as the level does.
    pub screens: BTreeMap<String, Arc<ScreenDef>>,
    /// Cutscenes. They name files as the level does.
    pub sequences: BTreeMap<String, Arc<Sequence>>,
    /// None if it is too large for that, and then it is in `land`.
    pub ground: Option<Ground>,
    pub land: Option<Land>,
    /// Animation graphs as in their files.
    pub(super) graph_files: BTreeMap<String, Arc<GraphDef>>,
    /// Those that are ready for the models they are used with. By asset names, the graph first.
    pub graphs: BTreeMap<(String, String), ReadyGraph>,
    /// Shapes to collide with that are ready for the start.
    _solids: Arc<Vec<Prepared>>,
    /// The files that it was loaded with.
    instead: Instead,
    /// What players compare to know that they have the same level, if anybody else plays.
    pub(super) fingerprint: Option<[u8; 32]>,
}

/// The model and the graph of components that have both.
fn graph_of(parts: &Components) -> Option<(&str, &str)> {
    let model = parts.model.as_ref()?;
    match &model.animation {
        Some(Animation::Graph(graph)) => Some((graph, &model.asset)),
        _ => None,
    }
}

/// Where the files of a game are, for every thread that reads them.
#[derive(Debug, Default)]
pub struct Files {
    root: PathBuf,
    known: BTreeMap<String, Arc<Model>>,
    /// Files that the language of the player has in the place of others.
    instead: Instead,
    held: Arc<Held>,
}

/// By path, with the SHA-256 that it was compared with. Whoever needs one that is being read waits
/// for that.
type Held = Mutex<BTreeMap<String, Arc<Mutex<Option<(Option<String>, FileBytes)>>>>>;

impl Files {
    /// The same files in another language.
    pub(super) fn with(&self, instead: Instead) -> Self {
        Self {
            root: self.root.clone(),
            known: self.known.clone(),
            instead,
            held: self.held.clone(),
        }
    }

    pub(super) fn instead(&self) -> &Instead {
        &self.instead
    }

    /// Where the file of an asset is.
    pub(super) fn path(&self, asset: &Asset) -> PathBuf {
        let own = self.instead.get(&asset.path);
        self.root.join(own.unwrap_or(&asset.path))
    }

    /// Reads a file of the project that is no asset of a level.
    pub(super) fn read(&self, path: &str) -> Result<Vec<u8>, String> {
        let path = inside(&self.root, path).ok_or("it points outside the project")?;
        std::fs::read(path).map_err(|e| e.to_string())
    }

    /// Reads and decodes a model of a level.
    pub fn model(&self, level: &LevelDocument, name: &str) -> Result<Model, String> {
        let asset = level.assets.get(name);
        let asset = asset.filter(|asset| asset.kind == AssetKind::Model);
        let asset = asset.ok_or("the level has no such model")?;
        Model::held(&self.held(level, name)?, |uri| {
            self.beside(level, asset, uri)
        })
    }

    /// A file for somebody who may need it again later, compared like in [`Self::bytes`]. Many models
    /// can have the same picture, and all of them get the same one.
    pub fn held(&self, level: &LevelDocument, name: &str) -> Result<FileBytes, String> {
        let asset = level.assets.get(name);
        let asset = asset.ok_or_else(|| format!("there is no asset `{name}`"))?;
        let own = self.instead.get(&asset.path);
        let path = own.unwrap_or(&asset.path);
        let sum = own.is_none().then(|| asset.sha256.clone());
        let slot = {
            let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
            held.entry(path.clone()).or_default().clone()
        };
        let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((known, file)) = &*slot
            && *known == sum
            && file.is_current()
        {
            return Ok(file.clone());
        }
        let read = match own {
            Some(own) => {
                let read = FileBytes::open(&self.root.join(own), u64::MAX);
                read.map_err(|e| format!("{own}: {e}"))
            }
            None => asset.hold(&self.root).map_err(|e| e.to_string()),
        };
        let (file, _) = read?;
        *slot = Some((sum, file.clone()));
        Ok(file)
    }

    /// Reads a file and compares it with the size and hash in the level. One that a language has in
    /// its place is not in the level, so that levels do not change with their translations.
    pub fn bytes(&self, level: &LevelDocument, name: &str) -> Result<Vec<u8>, String> {
        let asset = level.assets.get(name);
        if let Some(own) = asset.and_then(|asset| self.instead.get(&asset.path)) {
            return std::fs::read(self.root.join(own)).map_err(|e| format!("{own}: {e}"));
        }
        level
            .read_asset(&self.root, name)
            .map_err(|e| e.to_string())
    }

    /// Width and height of a picture, from the start of its file.
    pub fn picture_size(&self, level: &LevelDocument, name: &str) -> Result<[u32; 2], String> {
        use std::io::Read as _;
        let asset = level.assets.get(name);
        let asset = asset.filter(|asset| asset.kind == AssetKind::Texture);
        let asset = asset.ok_or_else(|| format!("the level has no texture `{name}`"))?;
        let shown = |error: std::io::Error| format!("texture `{name}`: {error}");
        let mut file = std::fs::File::open(self.path(asset)).map_err(shown)?;
        let all = file.metadata().map_err(shown)?.len();
        // Photos can have a small picture and a lot of text before their size.
        let mut start = Vec::new();
        for most in [1 << 12, all] {
            let more = most.saturating_sub(start.len() as u64);
            (&mut file)
                .take(more)
                .read_to_end(&mut start)
                .map_err(shown)?;
            if let Some(size) = picture_size(&start) {
                return Ok(size);
            }
        }
        Err(format!("texture `{name}` is neither PNG, JPEG nor KTX2"))
    }

    /// Reads a file that a model names, which has to be an asset of the level too.
    fn beside(&self, level: &LevelDocument, model: &Asset, uri: &str) -> Result<FileBytes, String> {
        let (name, _) = neighbour(level, model, uri)?;
        self.held(level, name)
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
    Graph(GraphDef),
    Effect(LoadedEffect),
    Decal(LoadedDecal),
    Material(MaterialFile),
    Mind(MindDef),
    Screen(ScreenDef),
    Sequence(SequenceDef),
    Bank(SoundBank),
    Model(Arc<Model>),
    Texture(FileBytes),
    Sound(Vec<u8>),
    Font(Vec<u8>),
    Ground(Land),
    /// Read by the models that name it.
    Data,
}

impl Loader {
    /// Reads what the level needs to begin and checks each file against the size and hash in the
    /// level.
    pub fn run(&self) -> Result<LoadedLevel, String> {
        let name = &self.name;
        let named = |error: String| format!("level `{name}`: {error}");
        let mut document = self.document.clone();
        let mut entities = document.resolve().map_err(|e| named(e.to_string()))?;
        let mut laid = Laid::default();
        // Roads change the ground, so a large one is opened before anything stands on it.
        let mut opened = None;
        if has_paths(&entities) || copies_have_paths(&document) {
            let land = self.land(&mut opened).map_err(named)?;
            let with = lay(&document, &entities, land).map_err(named)?;
            document = Arc::new(with.document);
            entities = with.entities;
            laid = with.laid;
        }
        let document = &document;
        let parts = document.world.parts.is_some() && !self.whole;
        let sizes = if parts { self.sizes() } else { BTreeMap::new() };
        let size = |model: &str| sizes.get(model).copied().unwrap_or(0.0);
        let map = Map::new(document, &entities, |model| laid.reach(model, size));
        let heard = heard(document, &entities);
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

        let terrain = document.terrain.as_ref();
        let mut loaded = LoadedLevel {
            name: name.clone(),
            entities,
            map,
            scripts: BTreeMap::new(),
            models: BTreeMap::new(),
            textures: BTreeMap::new(),
            sounds: BTreeMap::new(),
            fonts: BTreeMap::new(),
            banks: LevelSoundBanks::default(),
            effects: BTreeMap::new(),
            decals: BTreeMap::new(),
            material_files: BTreeMap::new(),
            materials: BTreeMap::new(),
            mind_files: BTreeMap::new(),
            minds: BTreeMap::new(),
            screens: BTreeMap::new(),
            sequences: BTreeMap::new(),
            ground: terrain.filter(|t| t.file.is_none()).map(Ground::new),
            // What an editor has made of it, or else the file.
            land: terrain.and_then(|t| t.land.clone()),
            graph_files: BTreeMap::new(),
            graphs: BTreeMap::new(),
            document: document.clone(),
            laid: Arc::new(laid),
            _solids: Arc::default(),
            instead: self.files.instead.clone(),
            fingerprint: None,
        };
        // One run shows everything that is wrong.
        let mut problems = Vec::new();
        // These are small and say what else is needed.
        let small = |kind| {
            matches!(
                kind,
                AssetKind::Font
                    | AssetKind::Script
                    | AssetKind::Animation
                    | AssetKind::Effect
                    | AssetKind::Decal
                    | AssetKind::Material
                    | AssetKind::Mind
                    | AssetKind::Screen
                    | AssetKind::Sequence
                    | AssetKind::SoundBank
            )
        };
        let sequences = self.read(&mut loaded, &mut problems, |_, asset| small(asset.kind));
        match LevelSoundBanks::merge(std::mem::take(&mut loaded.banks.banks)) {
            Ok(banks) => loaded.banks = banks,
            Err(error) => problems.push(format!("level `{name}`: {error}")),
        }
        loaded.make_sequences(&sequences, &mut problems);
        loaded.make_minds(&mut problems);
        loaded.make_materials(&mut problems);
        let unknown = heard.iter().filter_map(|sound| loaded.unknown_sound(sound));
        problems.extend(unknown.map(|problem| format!("level `{name}`: {problem}")));
        let used = loaded.used();
        self.read(&mut loaded, &mut problems, |name, asset| {
            let known = opened.as_deref() == Some(name);
            !small(asset.kind) && !known && (!parts || used.contains(name))
        });
        loaded.make_laid(
            &self.files,
            |name| !parts || used.contains(name),
            &mut problems,
        );
        loaded.make_graphs(!parts, &mut problems);
        loaded.check_worn(!parts, &mut problems);
        loaded.make_pieces(!parts, &self.files, &mut problems);
        if !problems.is_empty() {
            return Err(problems.join("\n"));
        }
        loaded._solids = Arc::new(loaded.prepare());
        if self.linked {
            let text = self.document.to_text().map_err(|e| e.to_string())?;
            loaded.fingerprint = Some(foundation::sha256::sha256(text.as_bytes()));
        }
        Ok(loaded)
    }

    /// Opens the large ground of the level, if it has one that nobody has opened yet, and says which
    /// asset that is.
    fn land(&self, opened: &mut Option<String>) -> Result<Option<Land>, String> {
        let terrain = self.document.terrain.as_ref();
        let file = terrain.and_then(|terrain| terrain.file.as_ref());
        let (Some(terrain), Some(file)) = (terrain, file) else {
            return Ok(None);
        };
        if terrain.land.is_some() {
            return Ok(None);
        }
        let asset = self.document.assets.get(file);
        let asset = asset.ok_or_else(|| format!("the level has no asset `{file}`"))?;
        let named = |error: String| format!("asset `{file}` ({}): {error}", asset.path);
        let Loaded::Ground(land) = self.file(file, asset).map_err(named)? else {
            return Err(named("it is no ground".to_owned()));
        };
        self.fits(asset, &land)?;
        *opened = Some(file.clone());
        Ok(Some(land))
    }

    /// Whether the ground has as many layers as the level says.
    fn fits(&self, asset: &Asset, land: &Land) -> Result<(), String> {
        let terrain = self.document.terrain.as_ref();
        let layers = terrain.map_or(0, |terrain| terrain.layers.len());
        if land.layers() == layers {
            return Ok(());
        }
        Err(format!(
            "the ground has {layers} layers, but `{}` is for {}",
            asset.path,
            land.layers()
        ))
    }

    /// Reads the assets that are `wanted`, several at a time. Hands out sequences, which need each
    /// other.
    fn read(
        &self,
        loaded: &mut LoadedLevel,
        problems: &mut Vec<String>,
        wanted: impl Fn(&str, &Asset) -> bool,
    ) -> BTreeMap<String, SequenceDef> {
        let mut sequences = BTreeMap::new();
        let assets = self.document.assets.iter();
        let assets: Vec<_> = assets.filter(|(name, asset)| wanted(name, asset)).collect();
        let files = side_by_side(&assets, |(name, asset)| self.file(name, asset));
        for ((name, asset), file) in assets.into_iter().zip(files) {
            let asset_name = name.clone();
            match file {
                Ok(Loaded::Script(text)) => {
                    loaded.scripts.insert(asset.path.clone(), text);
                }
                Ok(Loaded::Graph(graph)) => {
                    loaded.graph_files.insert(asset_name, Arc::new(graph));
                }
                Ok(Loaded::Effect(effect)) => {
                    loaded.effects.insert(asset_name, Arc::new(effect));
                }
                Ok(Loaded::Decal(decal)) => {
                    loaded.decals.insert(asset_name, Arc::new(decal));
                }
                Ok(Loaded::Material(material)) => {
                    loaded.material_files.insert(asset_name, material);
                }
                Ok(Loaded::Mind(mind)) => {
                    loaded.mind_files.insert(asset_name, mind);
                }
                Ok(Loaded::Screen(screen)) => {
                    loaded.screens.insert(asset_name, Arc::new(screen));
                }
                Ok(Loaded::Sequence(sequence)) => {
                    sequences.insert(asset_name, sequence);
                }
                Ok(Loaded::Bank(bank)) => {
                    loaded.banks.banks.insert(asset_name, Arc::new(bank));
                }
                Ok(Loaded::Model(model)) => {
                    loaded.models.insert(asset_name, model);
                }
                Ok(Loaded::Texture(file)) => {
                    loaded.textures.insert(asset_name, file);
                }
                Ok(Loaded::Sound(bytes)) => {
                    loaded.sounds.insert(asset_name, bytes.into());
                }
                Ok(Loaded::Font(bytes)) => {
                    loaded.fonts.insert(asset_name, bytes.into());
                }
                Ok(Loaded::Ground(land)) => {
                    let terrain = self.document.terrain.as_ref();
                    if terrain.is_some_and(|t| t.file.as_ref() == Some(name)) {
                        if loaded.land.is_none()
                            && let Err(problem) = self.fits(asset, &land)
                        {
                            problems.push(format!("level `{}`: {problem}", self.name));
                        }
                        loaded.land.get_or_insert(land);
                    }
                }
                Ok(Loaded::Data) => {}
                Err(problem) => problems.push(format!(
                    "level `{}`: asset `{name}` ({}): {problem}",
                    self.name, asset.path
                )),
            }
        }
        sequences
    }

    fn file(&self, name: &str, asset: &Asset) -> Result<Loaded, String> {
        if let Some(own) = self
            .files
            .instead
            .get(&asset.path)
            .filter(|_| !can_differ(asset.kind))
        {
            return Err(format!(
                "a language cannot have `{own}` instead: only pictures, sounds and screens can differ"
            ));
        }
        if let Some(model) = self.files.known.get(&asset.sha256) {
            return Ok(Loaded::Model(model.clone()));
        }
        let bytes = || self.files.bytes(&self.document, name);
        let text = || String::from_utf8(bytes()?).map_err(|_| "is not UTF-8 text".to_owned());
        let picture = |file: &str| {
            let (name, picture) = neighbour(&self.document, asset, file)?;
            match picture.kind {
                AssetKind::Texture => Ok(name.clone()),
                _ => Err(format!("`{file}` is no picture")),
            }
        };
        Ok(match asset.kind {
            AssetKind::Script => Loaded::Script(text()?),
            AssetKind::Animation => {
                Loaded::Graph(GraphDef::from_json(&text()?).map_err(|e| e.to_string())?)
            }
            AssetKind::Effect => Loaded::Effect(LoadedEffect::new(bytes()?, picture)?),
            AssetKind::Decal => Loaded::Decal(LoadedDecal::new(bytes()?, picture)?),
            AssetKind::Material => {
                let mut material = MaterialFile::from_json(&text()?)?;
                material.files_mut(&mut |what, file| {
                    let (_, found) = neighbour(&self.document, asset, file)?;
                    let (kind, is) = match what {
                        MaterialUse::Picture => (AssetKind::Texture, "picture"),
                        MaterialUse::Material => (AssetKind::Material, "material"),
                        MaterialUse::Sound => (AssetKind::Sound, "sound"),
                        MaterialUse::Effect => (AssetKind::Effect, "effect"),
                    };
                    if found.kind != kind {
                        return Err(format!("`{file}` is no {is}"));
                    }
                    file.clone_from(&found.path);
                    Ok(())
                })?;
                Loaded::Material(material)
            }
            AssetKind::Mind => Loaded::Mind(MindDef::from_json(&text()?)?),
            AssetKind::Screen => {
                let mut screen = ScreenDef::from_json(&text()?)?;
                screen.files_mut(&mut |what, file| {
                    let (name, found) = neighbour(&self.document, asset, file)?;
                    match (what, found.kind) {
                        (FileUse::Picture, AssetKind::Texture)
                        | (FileUse::Font, AssetKind::Font) => file.clone_from(name),
                        (FileUse::Picture, _) => return Err(format!("`{file}` is no picture")),
                        (FileUse::Font, _) => return Err(format!("`{file}` is no font")),
                    }
                    Ok(())
                })?;
                Loaded::Screen(screen)
            }
            AssetKind::Sequence => {
                let mut sequence = SequenceDef::from_json(&text()?)?;
                sequence.files_mut(&mut |what, file| {
                    let (name, found) = neighbour(&self.document, asset, file)?;
                    let (kind, is) = match what {
                        SceneFile::Clips => (AssetKind::Model, "model"),
                        SceneFile::Sound => (AssetKind::Sound, "sound"),
                        SceneFile::SoundBank => (AssetKind::SoundBank, "sound bank"),
                        SceneFile::Sequence => (AssetKind::Sequence, "sequence"),
                    };
                    if found.kind != kind {
                        return Err(format!("`{file}` is no {is}"));
                    }
                    file.clone_from(name);
                    Ok(())
                })?;
                Loaded::Sequence(sequence)
            }
            AssetKind::Model => Loaded::Model(Arc::new(self.files.model(&self.document, name)?)),
            AssetKind::Texture | AssetKind::ColorTable => {
                Loaded::Texture(self.files.held(&self.document, name)?)
            }
            AssetKind::Sound => Loaded::Sound(bytes()?),
            AssetKind::Font => Loaded::Font(bytes()?),
            AssetKind::SoundBank => {
                Loaded::Bank(SoundBank::from_json(&text()?, asset, &self.document)?)
            }
            AssetKind::Ground => {
                let path = asset.verify(&self.files.root).map_err(|e| e.to_string())?;
                Loaded::Ground(Land::open(&path)?)
            }
            AssetKind::Data => self
                .files
                .held(&self.document, name)
                .map(|_| Loaded::Data)?,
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

/// Whether a language can have its own file for such an asset. What decides how a game goes is the
/// same for everybody.
fn can_differ(kind: AssetKind) -> bool {
    matches!(
        kind,
        AssetKind::Texture | AssetKind::Sound | AssetKind::Screen
    )
}

impl LoadedLevel {
    /// The level with the files of another language. Models keep the pictures that they have.
    pub(super) fn with_files(&self, files: &Arc<Files>) -> Result<Self, String> {
        let mut out = self.clone();
        let loader = Loader {
            files: files.clone(),
            name: self.name.clone(),
            document: self.document.clone(),
            linked: self.fingerprint.is_some(),
            whole: false,
        };
        let mut problems = Vec::new();
        loader.read(&mut out, &mut problems, |name, asset| {
            // Reading one that cannot differ says so.
            let here = !can_differ(asset.kind)
                || self.textures.contains_key(name)
                || self.sounds.contains_key(name)
                || self.screens.contains_key(name);
            here && loader.files.instead.get(&asset.path) != self.instead.get(&asset.path)
        });
        out.instead = files.instead.clone();
        match problems.is_empty() {
            true => Ok(out),
            false => Err(problems.join("\n")),
        }
    }

    /// Files that the language of the player has in the place of others.
    pub(super) fn instead(&self) -> &Instead {
        &self.instead
    }

    /// The assets that have to be there at the start of a level in parts, besides what is small.
    fn used(&self) -> BTreeSet<String> {
        let mut out: BTreeSet<String> = self.document.world.sky.texture.iter().cloned().collect();
        out.extend(self.document.world.color_table.clone());
        let terrain = self.document.terrain.iter();
        for layer in terrain.clone().flat_map(|terrain| &terrain.layers) {
            out.extend(layer.texture.iter().chain(&layer.normal).cloned());
        }
        out.extend(terrain.filter_map(|terrain| terrain.file.clone()));
        // Any script can open a screen or start an effect at any time.
        let files = self.screens.values().flat_map(|screen| screen.files());
        let pictures = files.filter(|(what, _)| *what == FileUse::Picture);
        out.extend(pictures.map(|(_, name)| name));
        let sequences = self.sequences.values();
        let files = sequences.flat_map(|sequence| sequence.def().files());
        out.extend(files.map(|(_, name)| name));
        let effects = self.effects.values();
        out.extend(effects.flat_map(|effect| effect.pictures.values().cloned()));
        let decals = self.decals.values();
        out.extend(decals.flat_map(|decal| decal.pictures.iter().flatten().cloned()));
        let materials = self.materials.values();
        out.extend(materials.flat_map(|material| material.pictures.iter().flatten().cloned()));
        for entity in &self.entities {
            let parts = &entity.components;
            if let Some(Shape::Mesh(asset)) = parts.collider.as_ref().map(|c| &c.shape) {
                out.insert(asset.clone());
            }
            out.extend(parts.model.iter().map(|model| model.asset.clone()));
            if let Some((graph, _)) = graph_of(parts)
                && let Some(def) = self.graph_files.get(graph)
                && let Ok(files) = clip_files(&self.document, graph, def)
            {
                out.extend(files.into_values());
            }
        }
        out
    }

    /// Makes the models that paths need and that are `wanted`.
    fn make_laid(
        &mut self,
        files: &Files,
        wanted: impl Fn(&str) -> bool,
        problems: &mut Vec<String>,
    ) {
        let laid = self.laid.clone();
        laid.know(&self.models);
        let names: Vec<_> = laid.names().filter(|name| wanted(name)).collect();
        let made = side_by_side(&names, |name| laid.model(files, &self.document, name));
        for (name, made) in names.into_iter().zip(made) {
            match made {
                Ok(model) => {
                    self.models.insert(name.clone(), Arc::new(model));
                }
                Err(error) => problems.push(format!("level `{}`: {name}: {error}", self.name)),
            }
        }
    }

    /// Puts sequences together with those that they name, and looks whether everything is there that
    /// they need.
    fn make_sequences(
        &mut self,
        files: &BTreeMap<String, SequenceDef>,
        problems: &mut Vec<String>,
    ) {
        fn make(
            name: &str,
            files: &BTreeMap<String, SequenceDef>,
            done: &mut BTreeMap<String, Result<Arc<Sequence>, String>>,
        ) -> Result<Arc<Sequence>, String> {
            if let Some(known) = done.get(name) {
                return known.clone();
            }
            // What names itself, also by way of others, finds this.
            done.insert(name.to_owned(), Err("it plays itself".to_owned()));
            let def = files.get(name).ok_or("it could not be read")?.clone();
            let made = Sequence::new(def, |other| make(other, files, done)).map(Arc::new);
            done.insert(name.to_owned(), made.clone());
            made
        }
        let mut done = BTreeMap::new();
        for (name, def) in files {
            let mut wrong = Vec::new();
            match make(name, files, &mut done) {
                Ok(sequence) => {
                    self.sequences.insert(name.clone(), sequence);
                }
                Err(why) => wrong.push(why),
            }
            for role in &def.roles {
                if let Some(prefab) = role.spawn.as_ref()
                    && !self.document.prefabs.contains_key(prefab)
                {
                    wrong.push(format!(
                        "role `{}`: the level has no prefab `{prefab}`",
                        role.name
                    ));
                }
            }
            for sound in def.sounds.iter().filter(|sound| sound.event.is_some()) {
                wrong.extend(self.unknown_sound(&(sound.sound.clone(), sound.event.clone())));
            }
            let path = (self.document.assets.get(name)).map_or("", |asset| asset.path.as_str());
            let level = &self.name;
            let wrong = wrong.into_iter();
            problems.extend(
                wrong.map(|why| format!("level `{level}`: asset `{name}` ({path}): {why}")),
            );
        }
    }

    /// What is wrong with the names in a sound component.
    pub(super) fn unknown_sound(
        &self,
        (asset, event): &(String, Option<String>),
    ) -> Option<String> {
        if let Some(event) = event {
            // A bank that is not there has been reported already.
            let bank = self.banks.banks.get(asset)?;
            return (!bank.events.events.contains_key(event))
                .then(|| format!("sound bank `{asset}` has no event `{event}`"));
        }
        let assets = &self.document.assets;
        let file = (assets.get(asset)).is_some_and(|asset| asset.kind == AssetKind::Sound);
        (!file && !self.banks.has_event(asset)).then(|| {
            format!("sound `{asset}` is neither a sound asset nor an event in any sound bank")
        })
    }

    /// Makes animation graphs ready for the models that have them. `all` counts those of prefabs
    /// too, which are spawned later.
    fn make_graphs(&mut self, all: bool, problems: &mut Vec<String>) {
        let prefabs = self.document.prefabs.values().filter(|_| all);
        let nodes = prefabs.flat_map(|prefab| prefab.nodes.values());
        let parts = self.entities.iter().map(|entity| &entity.components);
        let parts = parts.chain(nodes.map(|node| &node.components));
        for (graph, model) in parts.filter_map(graph_of).collect::<BTreeSet<_>>() {
            // What is not there has been said already.
            let (Some(def), Some(on)) = (self.graph_files.get(graph), self.models.get(model))
            else {
                continue;
            };
            let ready = clip_files(&self.document, graph, def).and_then(|files| {
                make_graph(on, def, |file| self.models.get(files.get(file)?).cloned())
            });
            match ready {
                Ok(ready) => {
                    let key = (graph.to_owned(), model.to_owned());
                    self.graphs.insert(key, ready);
                }
                Err(error) => problems.push(format!(
                    "level `{}`: {}: {error}",
                    self.name,
                    graph_on(graph, model)
                )),
            }
        }
    }

    /// Puts the nodes of all materials together with the values of those that are instances.
    fn make_materials(&mut self, problems: &mut Vec<String>) {
        let files = std::mem::take(&mut self.material_files);
        let table = &self.document.assets;
        let named = |path: &str| table.iter().find(|(_, asset)| asset.path == path);
        for (name, file) in &files {
            let unfolded = file.clone().unfold(|path| {
                let found = named(path).and_then(|(name, _)| files.get(name));
                // It has been said already if it is there but cannot be read.
                found
                    .cloned()
                    .ok_or_else(|| "it could not be read".to_owned())
            });
            let made = unfolded.and_then(|(def, wrong)| {
                if !wrong.is_empty() {
                    let wrong: Vec<_> = wrong.iter().map(|name| format!("`{name}`")).collect();
                    let wrong = wrong.join(", ");
                    return Err(format!(
                        "what it is made from has no such parameter: {wrong}"
                    ));
                }
                let name = |path: &str| match named(path) {
                    Some((name, _)) => Ok(name.clone()),
                    None => Err(format!("`{path}` is no asset of the level")),
                };
                LoadedMaterial::new(def, false, name).map_err(|fault| fault.to_string())
            });
            match made {
                Ok(made) => {
                    self.materials.insert(name.clone(), Arc::new(made));
                }
                Err(error) => problems.push(format!(
                    "level `{}`: asset `{name}` ({}): {error}",
                    self.name, table[name].path
                )),
            }
        }
    }

    /// Whether models have the materials that others are put in place of.
    fn check_worn(&self, all: bool, problems: &mut Vec<String>) {
        let prefabs = self.document.prefabs.values().filter(|_| all);
        let nodes = prefabs.flat_map(|prefab| prefab.nodes.values());
        let parts = self.entities.iter().map(|entity| &entity.components);
        let parts = parts.chain(nodes.map(|node| &node.components));
        let mut worn = BTreeSet::new();
        for model in parts.filter_map(|parts| parts.model.as_ref()) {
            let named = model.materials.keys().filter(|part| !part.is_empty());
            worn.extend(named.map(|part| (&model.asset, part)));
        }
        let plants = self.document.terrain.iter().flat_map(|t| &t.plants);
        for (model, plant) in plants.filter_map(|plant| Some((plant.model.as_ref()?, plant))) {
            let named = plant.materials.keys().filter(|part| !part.is_empty());
            worn.extend(named.map(|part| (model, part)));
        }
        for (name, part) in worn {
            // A model that is not there has been said already.
            let model = self.models.get(name);
            if let Some(model) = model.filter(|m| materials_named(m, part).next().is_none()) {
                problems.push(format!(
                    "level `{}`: model `{name}` has no material `{part}`, {}",
                    self.name,
                    names_of(model)
                ));
            }
        }
    }

    /// Cuts the models that can break. `all` counts those of prefabs too, at their own size.
    fn make_pieces(&mut self, all: bool, files: &Files, problems: &mut Vec<String>) {
        let mut wanted = BTreeMap::new();
        let mut want = |needs: Vec<Need>| {
            for need in needs {
                if let Some(recipe) = need.pieces {
                    wanted.insert(recipe.name(&need.model), (need.model, recipe));
                }
            }
        };
        want(needs_of(&self.entities));
        for prefab in self.document.prefabs.keys().filter(|_| all) {
            // A copy that cannot be made is reported by whoever makes it.
            want(copy_of(&self.document, 1, prefab).map_or(Vec::new(), |copy| needs_of(&copy)));
        }
        let wanted: Vec<_> = wanted.into_iter().collect();
        let made = side_by_side(&wanted, |(_, (model, recipe))| {
            // What is not there has been said already.
            let model = self.models.get(model)?;
            let picture = recipe.breakable.inside.as_ref();
            let picture = picture.map(|name| files.held(&self.document, name));
            let picture = picture.transpose();
            Some(picture.and_then(|picture| cook(model, recipe, picture)))
        });
        for ((name, (model, _)), made) in wanted.into_iter().zip(made) {
            match made {
                Some(Ok(pieces)) => {
                    self.models.insert(name, Arc::new(pieces));
                }
                Some(Err(error)) => {
                    problems.push(format!("level `{}`: model `{model}`: {error}", self.name))
                }
                None => {}
            }
        }
    }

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

/// The names in all sound components of a level, including those that come later.
fn heard(
    document: &LevelDocument,
    entities: &[ResolvedEntity],
) -> BTreeSet<(String, Option<String>)> {
    let prefabs = document.prefabs.values();
    let nodes = prefabs.flat_map(|prefab| prefab.nodes.values());
    let parts = entities.iter().map(|entity| &entity.components);
    let parts = parts.chain(nodes.map(|node| &node.components));
    let sounds = parts.flat_map(|parts| {
        let own = parts.sound.iter();
        let own = own.map(|sound| (sound.asset.clone(), sound.event.clone()));
        let breaks = parts.breakable.iter().filter_map(|b| b.sound.clone());
        own.chain(breaks.map(|sound| (sound, None)))
    });
    let layers = document.terrain.iter().flat_map(|ground| &ground.layers);
    let ground = layers.flat_map(|layer| [&layer.step, &layer.hit].into_iter().flatten());
    sounds
        .chain(ground.map(|sound| (sound.clone(), None)))
        .collect()
}

/// The models that an animation graph takes clips from, by their path as written in the graph.
pub(super) fn clip_files(
    level: &LevelDocument,
    graph: &str,
    def: &GraphDef,
) -> Result<BTreeMap<String, String>, String> {
    let asset = level.assets.get(graph);
    let asset = asset.ok_or_else(|| "it is no asset of the level".to_owned())?;
    let mut out = BTreeMap::new();
    for clip in &def.clips {
        let Some(file) = &clip.file else { continue };
        let found = neighbour(level, asset, file).and_then(|(name, other)| match other.kind {
            AssetKind::Model => Ok(name.clone()),
            _ => Err(format!("`{file}` is no model")),
        });
        let name = found.map_err(|e| format!("clip `{}`: {e}", clip.name))?;
        out.insert(file.clone(), name);
    }
    Ok(out)
}

/// Makes a graph ready for a model. `other` knows the models of [`clip_files`] by path.
pub(super) fn make_graph(
    on: &Model,
    def: &GraphDef,
    other: impl Fn(&str) -> Option<Arc<Model>>,
) -> Result<ReadyGraph, String> {
    let rig = on.rig.as_ref().ok_or("nothing in the model can move")?;
    let rig = rig.with_clips_of(def, |file| {
        let model = other(file).ok_or_else(|| format!("`{file}` is no model in the level"))?;
        let rig = model.rig.clone();
        rig.ok_or_else(|| format!("nothing in `{file}` moves"))
    })?;
    ReadyGraph::new(Arc::new(rig), def, &on.document)
}

pub(super) fn graph_on(graph: &str, model: &str) -> String {
    format!("animation graph `{graph}` on model `{model}`")
}

/// Does something with every item, on several threads if there are several items. As it may read
/// files, the threads are those for loading.
pub(super) fn side_by_side<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    Pool::beside().each(items.len(), |index| work(&items[index]))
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
        let languages = Languages::read(&root)?;
        Ok(Self {
            root,
            folder,
            levels,
            first,
            input,
            known: BTreeMap::new(),
            network,
            languages,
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
            instead: Instead::new(),
            held: Arc::default(),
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
        self.in_all_languages(name).map(|_| ())
    }

    /// A level with everything that it can ever need, and once more for each language that has files
    /// of its own.
    pub(super) fn in_all_languages(&self, name: &str) -> Result<Vec<LoadedLevel>, String> {
        let loader = self.loader(name, Arc::new(self.files()), false)?;
        let whole = Loader {
            whole: true,
            ..loader
        };
        let level = whole.run()?;
        let others = self.languages.with_files().map(|language| {
            let files = Arc::new(self.files_in(language));
            let read = level.with_files(&files);
            read.map_err(|e| format!("in {language}: {e}"))
        });
        let mut all = others.collect::<Result<Vec<_>, _>>()?;
        all.insert(0, level);
        Ok(all)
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

/// The asset that another one names by its path from there.
pub(super) fn neighbour<'a>(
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
