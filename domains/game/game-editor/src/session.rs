//! A level file that is open in the editor: the level, what its files look
//! like, and playing it without saving. It draws nothing and knows no toolkit.

use foundation::file_bytes::FileBytes;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use animation_core::graph_def::GraphDef;
use asset_db::catalog::{gltf_json, resolve_uri};
use decals::DecalDef;
use foundation::json::JsonValue;
use foundation::native::resolve_under_root;
use foundation::vec::{DVec3, Vec3};
use game_runtime::world::{Game, GameOptions, Model, PathScene, Project, SoundBank};
use game_ui::{FileUse, ScreenDef};
use live_link::land::{Land, TILE};
use live_link::level::LevelError;
use live_link::level_document::{
    Asset, AssetKind, Components, Decal, Effect, Entity, LevelDocument, Sequence, Sound, Terrain,
    write_level,
};
use materials::MaterialFile;
use minds::MindDef;
use sequence::SequenceDef;
use vfx::EffectDef;

use crate::commands::recording::Recorder;
use crate::level_edit::{EditError, LevelEditor, ModelShapes, Near, Reach, State, Viewport};

mod files;
mod laid;
mod moment;
mod navigation;

pub use moment::{Moment, Reads};
pub use navigation::{NavShown, SurfaceView};

use crate::heights;
use files::{Files, Stamp};

/// An open level.
pub struct Session {
    pub editor: LevelEditor,
    path: PathBuf,
    root: PathBuf,
    files: Files,
    shapes: ModelShapes,
    /// The level file as it was when it was last read or written here.
    file: Option<Stamp>,
    /// Large ground as its file has it.
    land: Option<Land>,
    /// Why that file cannot be used.
    land_problem: Option<String>,
    others: Others,
    laid: laid::Laid,
    rehearsing: moment::Rehearsing,
    /// Something was read since [`Self::update`] was last asked, while a command waited for it.
    news: bool,
    /// For the place under the mouse, which is asked for in every frame.
    reach: Mutex<Reach>,
    /// The level as it was when its files were last looked through.
    read: Option<State>,
    /// Whether commands wait for files.
    pub(crate) patient: bool,
    /// Whether a script of [`crate::commands`] runs.
    pub(crate) scripting: bool,
    /// Writes down what is done, if somebody asked for that.
    pub(crate) recorder: Option<Recorder>,
    /// Whether a command runs that is written down as a whole.
    pub(crate) noting: bool,
    /// Whether saving goes on beside the window.
    pub(crate) beside: bool,
    writing: Option<Writing>,
    /// What became of the last one, until somebody asks.
    written: Option<Result<(), EditError>>,
}

/// The level on its way to the disk. Dropping it waits until it is there.
struct Writing {
    path: PathBuf,
    /// The step that the text has last.
    step: u64,
    thread: Option<JoinHandle<Result<Option<Stamp>, LevelError>>>,
}

impl Drop for Writing {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            // Nobody is left who could be told.
            let _ = thread.join();
        }
    }
}

/// Opens the file of large ground. Tiles are read from it when they are needed.
fn open_land(root: &Path, level: &mut LevelDocument) -> Result<Option<Land>, String> {
    let Some(terrain) = &mut level.terrain else {
        return Ok(None);
    };
    let asset = terrain
        .file
        .as_ref()
        .and_then(|name| level.assets.get(name));
    let Some(asset) = asset else {
        return Ok(None);
    };
    let path = resolve_under_root(root, "level", &asset.path).map_err(|e| e.to_string())?;
    let land = Land::open(&path)?;
    if land.layers() != terrain.layers.len() {
        return Err(format!(
            "it has {} layers, and the level {}",
            land.layers(),
            terrain.layers.len()
        ));
    }
    terrain.land = Some(land.clone());
    Ok(Some(land))
}

/// A file in the table that nothing in the level names. Scripts can use it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OtherFile {
    pub name: String,
    pub kind: AssetKind,
    pub path: String,
}

/// Who takes part in a cutscene.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cast {
    /// Their names, and the prefab that is made for one that nobody plays.
    pub roles: Vec<(String, Option<String>)>,
    /// The files that say so: the cutscene and its shots.
    pub files: Vec<String>,
}

/// What [`Session::other_files`] found, until something changes.
#[derive(Default)]
struct Others {
    /// The level that it is of.
    revision: Option<u64>,
    files: Vec<OtherFile>,
    /// The files that others name, as they were when they were read.
    needs: BTreeMap<String, (Option<Stamp>, Vec<String>)>,
}

fn refuse<T>(why: impl Into<String>) -> Result<T, EditError> {
    Err(EditError::Refused(why.into()))
}

fn wrong(path: &str, why: &dyn std::fmt::Display) -> EditError {
    EditError::Refused(format!("`{path}`: {why}"))
}

/// The path of a file that another one names from its own folder.
fn part(path: &str, file: &str, kind: AssetKind) -> Result<String, EditError> {
    let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
    let part = resolve_uri(folder, file)
        .ok_or_else(|| wrong(path, &format!("it points outside the project: `{file}`")))?;
    if kind_of(&part) == Some(kind) {
        return Ok(part);
    }
    Err(wrong(path, &format!("`{file}` is no {}", kind.as_str())))
}

fn kind_of_use(what: sequence::FileUse) -> AssetKind {
    match what {
        sequence::FileUse::Clips => AssetKind::Model,
        sequence::FileUse::Sound => AssetKind::Sound,
        sequence::FileUse::SoundBank => AssetKind::SoundBank,
        sequence::FileUse::Sequence => AssetKind::Sequence,
    }
}

/// The kind of asset that a file is by its ending.
pub fn kind_of(path: &str) -> Option<AssetKind> {
    let (_, ending) = path.rsplit_once('.')?;
    AssetKind::ALL
        .into_iter()
        .find(|kind| kind.extensions().contains(&ending))
}

impl Session {
    pub fn open(path: &Path) -> Result<Self, EditError> {
        let shown = |e: std::io::Error| EditError::Refused(format!("{}: {e}", path.display()));
        let path = path.canonicalize().map_err(shown)?;
        // Before reading, so that a change in between is noticed.
        let file = Stamp::of(&path);
        let level = LevelDocument::load_from_path(&path)?;
        Self::with(path, level, file)
    }

    /// A new level that will be saved as `path`.
    pub fn create(path: &Path, level: LevelDocument) -> Result<Self, EditError> {
        let shown = |e: std::io::Error| EditError::Refused(format!("{}: {e}", path.display()));
        if path.symlink_metadata().is_ok() {
            return refuse(format!("{} is already there", path.display()));
        }
        let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
        let folder = folder.unwrap_or(Path::new("."));
        std::fs::create_dir_all(folder).map_err(shown)?;
        let folder = folder.canonicalize().map_err(shown)?;
        let Some(name) = path.file_name() else {
            return refuse(format!("{} is no file name", path.display()));
        };
        let mut session = Self::with(folder.join(name), level, None)?;
        session.editor.mark_unsaved();
        Ok(session)
    }

    fn with(
        path: PathBuf,
        mut level: LevelDocument,
        file: Option<Stamp>,
    ) -> Result<Self, EditError> {
        let root = Project::root_of(&path).to_path_buf();
        let land = open_land(&root, &mut level);
        Ok(Self {
            land_problem: land.as_ref().err().cloned(),
            land: land.unwrap_or_default(),
            editor: LevelEditor::new(level)?,
            files: Files::new(root.clone()),
            shapes: ModelShapes::default(),
            path,
            root,
            file,
            others: Others::default(),
            laid: laid::Laid::default(),
            rehearsing: moment::Rehearsing::default(),
            news: false,
            reach: Mutex::default(),
            read: None,
            patient: true,
            scripting: false,
            recorder: None,
            noting: false,
            beside: false,
            writing: None,
            written: None,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The folder that asset paths start from.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Call this once for each frame. It never waits for a file. `true` if
    /// models, the sky or problems changed.
    pub fn update(&mut self) -> bool {
        self.read_on();
        std::mem::take(&mut self.news)
    }

    /// The same for commands that wait for files. Whoever draws the level still hears of the change.
    pub(crate) fn read_on(&mut self) {
        let moment = self.editor.moment();
        let moved = self.laid.moment != Some(moment);
        if moved {
            self.laid.moment = Some(moment);
            self.laid.pictures = self.editor.pictures_of_roads().cloned().collect();
        }
        // This runs in every frame, and all of it stays as it is while neither the level nor its
        // files change.
        let state = self.editor.state();
        let other = self.read != Some(state);
        let level = self.editor.level();
        let assets = &level.assets;
        let wanted = other.then(|| {
            let layers = level.terrain.iter().flat_map(|terrain| &terrain.layers);
            let pictures = layers
                .flat_map(|layer| [&layer.texture, &layer.normal])
                .chain([&level.world.sky.texture, &level.world.color_table])
                .flatten()
                .chain(&self.laid.pictures);
            pictures
                .filter_map(|name| Some(assets.get(name)?.path.clone()))
                .collect()
        });
        let mut changed = self.files.update(assets, wanted);
        if changed {
            self.others.revision = None;
        }
        let paths = (changed || moved).then(|| self.paths());
        let laid = self.laid.update(paths);
        if other || changed || laid {
            self.take_shapes();
        }
        if changed {
            self.editor.files_changed();
        }
        changed |= laid;
        if !Arc::ptr_eq(&self.laid.shown, self.editor.laid()) {
            self.editor.set_laid(self.laid.shown.clone());
        }
        self.read = Some(self.editor.state());
        if changed {
            self.forget_rehearsed();
        }
        self.news |= changed;
    }

    /// Finds the shapes and the joints of all models that are read, by their names in the level.
    fn take_shapes(&mut self) {
        let models = || {
            let assets = self.editor.level().assets.iter();
            assets.filter(|(_, asset)| asset.kind == AssetKind::Model)
        };
        let shapes = models().filter_map(|(name, asset)| {
            let shape = self.files.model(&asset.path)?.shape.clone()?;
            Some((name.clone(), shape))
        });
        let laid = self.laid.shapes.iter();
        let laid = laid.map(|(name, shape)| (name.clone(), shape.clone()));
        self.shapes = ModelShapes(shapes.chain(laid).collect());
        let figures = models().filter_map(|(name, asset)| {
            let joints = &self.files.model(&asset.path)?.joints;
            Some((name.clone(), joints.clone()))
        });
        let figures = figures.collect();
        self.editor.set_figures(figures);
    }

    /// The paths of the level that put something into it, with what is known of their files.
    fn paths(&self) -> PathScene {
        let mut scene = PathScene::default();
        for path in self.editor.laying_paths() {
            let prefabs = &self.editor.level().prefabs;
            scene.add(
                path,
                prefabs,
                |name| self.model(name),
                |name| self.picture(name),
            );
        }
        if !scene.paths.is_empty() {
            scene.ground = self.editor.shown_ground();
        }
        scene
    }

    /// What is wrong with paths.
    pub fn path_problems(&self) -> &[String] {
        &self.laid.shown.problems
    }

    /// Whether roads and what stands along paths are still being made for the last change.
    pub fn laying(&self) -> bool {
        self.laid.pending()
    }

    /// How many models are still being read.
    pub fn loading(&self) -> usize {
        self.files.loading()
    }

    /// Files of the project were changed just now. Without this it takes up to half a second until
    /// the session notices.
    pub fn files_changed(&mut self) {
        self.files.look_again();
    }

    /// Whether files may have changed that the session did not look at yet.
    pub(crate) fn unseen(&self) -> bool {
        self.files.unseen()
    }

    /// Begins to read a model of the project that is not in the level yet, so that nobody has to
    /// wait for it later. [`Self::loading`] counts it.
    pub fn expect(&mut self, path: &str) {
        let there = |path| resolve_under_root(&self.root, "level", path).is_ok_and(|p| p.is_file());
        if kind_of(path) == Some(AssetKind::Model) && there(path) {
            self.files.expect(path);
        }
    }

    /// What clicks test against.
    pub fn shapes(&self) -> &ModelShapes {
        &self.shapes
    }

    /// A model by its asset name, once it is read. While a changed file is
    /// read again, this is the old one.
    pub fn model(&self, asset: &str) -> Option<&Arc<Model>> {
        let asset = self.editor.level().assets.get(asset)?;
        Some(&self.files.model(&asset.path)?.model)
    }

    /// The models that are read, by asset name, and those that paths put into the level.
    pub fn models(&self) -> impl Iterator<Item = (&str, &Arc<Model>)> + Clone {
        let models = self.editor.level().assets.iter();
        let laid = self.laid.shown.models.iter();
        models
            .filter(|(_, asset)| asset.kind == AssetKind::Model)
            .filter_map(|(name, asset)| {
                Some((name.as_str(), &self.files.model(&asset.path)?.model))
            })
            .chain(laid.map(|(name, model)| (name.as_str(), model)))
    }

    /// The file with the picture of the sky, if the level has one and it is
    /// read.
    pub fn sky(&self) -> Option<&FileBytes> {
        self.picture(self.editor.level().world.sky.texture.as_ref()?)
    }

    /// The same for the color table of the level.
    pub fn colors(&self) -> Option<&FileBytes> {
        self.picture(self.editor.level().world.color_table.as_ref()?)
    }

    /// The file of a picture that the sky or the ground uses, by its asset name, once it is read.
    pub fn picture(&self, asset: &str) -> Option<&FileBytes> {
        let asset = self.editor.level().assets.get(asset)?;
        self.files.picture(&asset.path)
    }

    /// Files of the level that are missing or unusable, by asset name.
    pub fn problems(&self) -> Vec<(&str, &str)> {
        let level = self.editor.level();
        let ground = level.terrain.as_ref().filter(|t| t.land.is_none());
        let ground = ground
            .and_then(|terrain| Some((terrain.file.as_deref()?, self.land_problem.as_deref()?)));
        (level.assets.iter())
            .filter_map(|(name, asset)| Some((name.as_str(), self.files.problem(&asset.path)?)))
            .chain(ground)
            .collect()
    }

    /// Whether another program changed or removed the level file. Nobody can tell while it is
    /// written here.
    pub fn changed_outside(&self) -> bool {
        self.writing.is_none() && Stamp::of(&self.path) != self.file
    }

    // --- Adding files ------------------------------------------------------

    /// The asset names for files of the project, added to the level's table
    /// if they are not there yet, with everything a model needs besides. Give
    /// the result to [`Self::edit`].
    fn wanted(&mut self, path: &str) -> Result<(String, Vec<(String, Asset)>), EditError> {
        let Some(kind) = kind_of(path) else {
            return refuse(format!("`{path}` is no file that a level can use"));
        };
        let mut paths = vec![(kind, path.to_owned())];
        paths.extend(self.needs(kind, path)?);
        let mut seen = BTreeSet::new();
        paths.retain(|(_, path)| seen.insert(path.clone()));
        let table = &self.editor.level().assets;
        let mut new: Vec<(String, Asset)> = Vec::new();
        for (kind, path) in paths {
            if (table.values()).any(|asset| asset.path.eq_ignore_ascii_case(&path)) {
                continue;
            }
            let asset = self.files.entry(kind, &path).map_err(EditError::Refused)?;
            let taken = |name: &str| table.contains_key(name) || new.iter().any(|(n, _)| n == name);
            new.push((free_name(&path, taken), asset));
        }
        let all = table
            .iter()
            .chain(new.iter().map(|(name, asset)| (name, asset)));
        let name = all
            .filter(|(_, asset)| asset.path.eq_ignore_ascii_case(path))
            .map(|(name, _)| name.clone())
            .next();
        match name {
            Some(name) => Ok((name, new)),
            None => refuse(format!("`{path}` is not in the level")),
        }
    }

    /// The files that another file of the project names, and those that they name.
    fn needs(&self, kind: AssetKind, path: &str) -> Result<Vec<(AssetKind, String)>, EditError> {
        match kind {
            AssetKind::Model => self.parts_of(path),
            AssetKind::Animation => {
                let mut paths = Vec::new();
                for file in self.files_of_graph(path)? {
                    let parts = self.parts_of(&file)?;
                    paths.push((AssetKind::Model, file));
                    paths.extend(parts);
                }
                Ok(paths)
            }
            AssetKind::Effect => {
                let effect = EffectDef::from_json(&self.text_of(kind, path)?);
                let effect = effect.map_err(|e| wrong(path, &e))?;
                let picture =
                    |file| Ok((AssetKind::Texture, part(path, file, AssetKind::Texture)?));
                effect.pictures().into_iter().map(picture).collect()
            }
            AssetKind::Decal => {
                let decal = DecalDef::from_json(&self.text_of(kind, path)?);
                let decal = decal.map_err(|e| wrong(path, &e))?;
                let picture =
                    |file| Ok((AssetKind::Texture, part(path, file, AssetKind::Texture)?));
                decal.pictures().map(picture).collect()
            }
            AssetKind::Material => {
                // What it is an instance of can be one as well.
                let mut found: Vec<(AssetKind, String)> = Vec::new();
                let mut open = vec![path.to_owned()];
                while let Some(path) = open.pop() {
                    let material = MaterialFile::from_json(&self.text_of(kind, &path)?);
                    let material = material.map_err(|e| wrong(&path, &e))?;
                    for (what, file) in material.files() {
                        let kind = match what {
                            materials::FileUse::Picture => AssetKind::Texture,
                            materials::FileUse::Material => AssetKind::Material,
                            materials::FileUse::Sound => AssetKind::Sound,
                            materials::FileUse::Effect => AssetKind::Effect,
                        };
                        let file = (kind, part(&path, &file, kind)?);
                        if !found.contains(&file) {
                            match kind {
                                AssetKind::Material => open.push(file.1.clone()),
                                AssetKind::Effect => found.extend(self.needs(kind, &file.1)?),
                                _ => {}
                            }
                            found.push(file);
                        }
                    }
                }
                Ok(found)
            }
            AssetKind::Mind => {
                // Those that it goes on in, and those of theirs. One of them may name it again.
                let mut found: Vec<(AssetKind, String)> = Vec::new();
                let mut open = vec![path.to_owned()];
                while let Some(path) = open.pop() {
                    let mind = MindDef::from_json(&self.text_of(kind, &path)?);
                    let mind = mind.map_err(|e| wrong(&path, &e))?;
                    for file in mind.files() {
                        let file = (kind, part(&path, file, kind)?);
                        if !found.contains(&file) {
                            open.push(file.1.clone());
                            found.push(file);
                        }
                    }
                }
                Ok(found)
            }
            AssetKind::Screen => {
                let screen = ScreenDef::from_json(&self.text_of(kind, path)?);
                let screen = screen.map_err(|e| wrong(path, &e))?;
                let files = screen.files().into_iter().map(|(what, file)| {
                    let kind = match what {
                        FileUse::Picture => AssetKind::Texture,
                        FileUse::Font => AssetKind::Font,
                    };
                    Ok((kind, part(path, &file, kind)?))
                });
                files.collect()
            }
            AssetKind::SoundBank => {
                let sounds = self.sounds_of_bank(path)?.into_iter();
                Ok(sounds.map(|file| (AssetKind::Sound, file)).collect())
            }
            AssetKind::Sequence => {
                let all = self.sequence_and_shots(path)?;
                let mut files: Vec<(AssetKind, String)> = Vec::new();
                for (path, sequence) in &all {
                    for (what, file) in sequence.files() {
                        let kind = kind_of_use(what);
                        let file = part(path, &file, kind)?;
                        if kind != AssetKind::Sequence {
                            files.extend(self.needs(kind, &file)?);
                        }
                        files.push((kind, file));
                    }
                }
                files.sort();
                files.dedup();
                Ok(files)
            }
            AssetKind::Script => {
                let mut files: Vec<String> = Vec::new();
                let mut open = vec![path.to_owned()];
                while let Some(path) = open.pop() {
                    let text = self.text_of(kind, &path)?;
                    for module in game_script::requires(&path, &text) {
                        // One that is not there is an error in the script, and shows as that.
                        if !files.contains(&module) && self.root.join(&module).is_file() {
                            files.push(module.clone());
                            open.push(module);
                        }
                    }
                }
                Ok(files.into_iter().map(|file| (kind, file)).collect())
            }
            _ => Ok(Vec::new()),
        }
    }

    /// A cutscene with the shots in it, and those in them, each once and by its path. It comes
    /// first.
    fn sequence_and_shots(&self, path: &str) -> Result<Vec<(String, SequenceDef)>, EditError> {
        let mut all: Vec<(String, SequenceDef)> = Vec::new();
        let mut open = vec![path.to_owned()];
        while let Some(path) = open.pop() {
            if all.iter().any(|(known, _)| *known == path) {
                continue;
            }
            let sequence = SequenceDef::from_json(&self.text_of(AssetKind::Sequence, &path)?);
            let sequence = sequence.map_err(|e| wrong(&path, &e))?;
            for shot in sequence.shots.iter().rev() {
                open.push(part(&path, &shot.sequence, AssetKind::Sequence)?);
            }
            all.push((path, sequence));
        }
        Ok(all)
    }

    /// Who takes part in a cutscene and its shots.
    pub fn cast_of(&self, path: &str) -> Result<Cast, EditError> {
        let mut cast = Cast::default();
        for (path, sequence) in self.sequence_and_shots(path)? {
            for role in sequence.roles {
                match cast.roles.iter_mut().find(|(name, _)| *name == role.name) {
                    Some((_, spawn)) => *spawn = spawn.take().or(role.spawn),
                    None => cast.roles.push((role.name, role.spawn)),
                }
            }
            cast.files.push(path);
        }
        Ok(cast)
    }

    fn bank(&self, path: &str) -> Result<SoundBank, EditError> {
        let bank = SoundBank::read(&self.text_of(AssetKind::SoundBank, path)?);
        bank.map_err(|e| wrong(path, &e))
    }

    /// The events of a sound bank file, by name.
    pub fn events_of(&self, path: &str) -> Result<Vec<String>, EditError> {
        Ok(self.bank(path)?.events.events.into_keys().collect())
    }

    /// The events of all sound banks that the level has. A bank that cannot be read has none here, and
    /// is reported with the other files.
    pub fn level_events(&self) -> Vec<String> {
        let banks = self.editor.level().assets.values();
        let banks = banks.filter(|asset| asset.kind == AssetKind::SoundBank);
        let events = banks.filter_map(|bank| self.events_of(&bank.path).ok());
        let mut events: Vec<String> = events.flatten().collect();
        events.sort();
        events.dedup();
        events
    }

    /// The sound files of a bank. It writes a name of the level's table, a path in the project, or
    /// one that starts at its own folder.
    fn sounds_of_bank(&self, path: &str) -> Result<Vec<String>, EditError> {
        let bank = self.bank(path)?;
        let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
        let table = &self.editor.level().assets;
        let there = |path: &String| {
            let full = resolve_under_root(&self.root, "level", path);
            full.is_ok_and(|full| full.is_file())
        };
        let mut files = Vec::new();
        for sound in bank.sounds() {
            if table.contains_key(&sound) {
                continue;
            }
            let beside = resolve_uri(folder, &sound);
            let file = [Some(sound.clone()), beside]
                .into_iter()
                .flatten()
                .find(there);
            let file = file.ok_or_else(|| wrong(path, &format!("there is no `{sound}`")))?;
            if kind_of(&file) != Some(AssetKind::Sound) {
                return Err(wrong(path, &format!("`{file}` is no sound")));
            }
            files.push(file);
        }
        Ok(files)
    }

    /// The models that an animation graph takes clips from.
    fn files_of_graph(&self, path: &str) -> Result<Vec<String>, EditError> {
        let text = self.text_of(AssetKind::Animation, path)?;
        let graph = GraphDef::from_json(&text).map_err(|e| wrong(path, &e))?;
        let files = graph.clips.iter().filter_map(|clip| clip.file.as_ref());
        let files = files.map(|file| part(path, file, AssetKind::Model));
        files.collect()
    }

    fn text_of(&self, kind: AssetKind, path: &str) -> Result<String, EditError> {
        let bytes = Asset::contents(&self.root, kind, path)?;
        String::from_utf8(bytes).map_err(|e| wrong(path, &e))
    }

    /// The buffers and pictures of a glTF file.
    fn parts_of(&self, path: &str) -> Result<Vec<(AssetKind, String)>, EditError> {
        if path.ends_with(".glb") && self.files.model(path).is_some_and(|m| m.alone.is_some()) {
            return Ok(Vec::new());
        }
        let bytes = Asset::contents(&self.root, AssetKind::Model, path)?;
        let json = gltf_json(path, &bytes).map_err(EditError::Refused)?;
        let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
        let mut parts: Vec<(AssetKind, String)> = Vec::new();
        for list in ["buffers", "images"] {
            let entries = json.get(list).and_then(JsonValue::as_array).unwrap_or(&[]);
            for entry in entries {
                let uri = entry.get("uri").and_then(JsonValue::as_str);
                let Some(uri) = uri.filter(|uri| !uri.starts_with("data:")) else {
                    continue;
                };
                let Some(part) = resolve_uri(folder, uri) else {
                    return refuse(format!("`{path}` points outside the project: `{uri}`"));
                };
                let Some(kind) = kind_of(&part) else {
                    return refuse(format!("`{path}` needs `{part}`, which a level cannot use"));
                };
                if !parts.iter().any(|(_, known)| *known == part) {
                    parts.push((kind, part));
                }
            }
        }
        Ok(parts)
    }

    /// The name in the asset table for a file of the project, for a part that
    /// is about to use it. A file that is new to the level is added in a step
    /// called `label`, which later steps with the same `token` join.
    pub fn use_file(&mut self, path: &str, label: &str, token: u64) -> Result<String, EditError> {
        let (name, new) = self.wanted(path)?;
        if !new.is_empty() {
            self.editor.edit_live(label, token, |tx| {
                for (name, asset) in new {
                    tx.put_asset(&name, Some(asset));
                }
                Ok(())
            })?;
        }
        Ok(name)
    }

    /// As [`Self::use_file`], under a name of one's own. A file that came with another one, which
    /// knows it by its path, can still have it, and gives one away that a new file wants.
    pub fn use_file_as(&mut self, path: &str, name: &str, token: u64) -> Result<(), EditError> {
        let now = self.use_file(path, "Add File", token)?;
        if now == name {
            return Ok(());
        }
        let level = self.editor.level();
        if level.used_assets().contains(now.as_str()) {
            return refuse(format!("the level uses `{path}` as `{now}` already"));
        }
        let asset = level.assets[&now].clone();
        // A menu that was added first may have brought a picture that got this name.
        let yields = match level.assets.get(name).cloned() {
            None => None,
            Some(_) if level.used_assets().contains(name) || self.is_other(name) => {
                return refuse(format!("there is a file `{name}` in the level already"));
            }
            Some(part) => {
                let table = &self.editor.level().assets;
                Some((free_name(&part.path, |name| table.contains_key(name)), part))
            }
        };
        self.editor.edit_live("Add File", token, |tx| {
            tx.put_asset(&now, None);
            if let Some((other, part)) = yields {
                tx.put_asset(&other, Some(part));
            }
            tx.put_asset(name, Some(asset));
            Ok(())
        })
    }

    /// The files that nothing in the level and no other file of its table names, by name. They are
    /// there for scripts, which use them by these names.
    pub fn other_files(&mut self) -> &[OtherFile] {
        let revision = self.editor.revision();
        if self.others.revision != Some(revision) {
            self.others.files = self.find_others();
            self.others.revision = Some(revision);
        }
        &self.others.files
    }

    fn is_other(&mut self, name: &str) -> bool {
        self.other_files().iter().any(|file| file.name == name)
    }

    fn find_others(&mut self) -> Vec<OtherFile> {
        let mut known = std::mem::take(&mut self.others.needs);
        let level = self.editor.level();
        known.retain(|path, _| level.assets.values().any(|asset| asset.path == *path));
        let mut parts = BTreeSet::new();
        for asset in level.assets.values() {
            let now = Stamp::of(&self.root.join(&asset.path));
            if known.get(&asset.path).is_none_or(|(then, _)| *then != now) {
                // A file that cannot be read is a problem that shows elsewhere.
                let needs = self.needs(asset.kind, &asset.path).unwrap_or_default();
                let needs = needs.into_iter().map(|(_, path)| path).collect();
                known.insert(asset.path.clone(), (now, needs));
            }
            let (_, needs) = &known[&asset.path];
            parts.extend(needs.iter().map(|path| path.to_ascii_lowercase()));
        }
        let used = level.used_assets();
        let others = level.assets.iter().filter(|(name, asset)| {
            !used.contains(name.as_str()) && !parts.contains(&asset.path.to_ascii_lowercase())
        });
        let others = others.map(|(name, asset)| OtherFile {
            name: name.clone(),
            kind: asset.kind,
            path: asset.path.clone(),
        });
        let others = others.collect();
        self.others.needs = known;
        others
    }

    /// Takes one of [`Self::other_files`] out of the level, with the files that only it needed.
    pub fn remove_file(&mut self, name: &str, token: u64) -> Result<(), EditError> {
        if !self.other_files().iter().any(|file| file.name == name) {
            return refuse(format!("something in the level uses `{name}`"));
        }
        let level = self.editor.level();
        let needs = |path: &str| self.others.needs.get(path).map_or(&[][..], |(_, all)| all);
        let mut gone = vec![name.to_owned()];
        let used = level.used_assets();
        // A part may need more parts, so this goes on until nothing is added.
        let mut at = 0;
        while let Some(asset) = gone.get(at).and_then(|name| level.assets.get(name)) {
            at += 1;
            for part in needs(&asset.path) {
                let same = |path: &str| path.eq_ignore_ascii_case(part);
                let Some((part, _)) = level.assets.iter().find(|(_, a)| same(&a.path)) else {
                    continue;
                };
                let still = level.assets.iter().any(|(name, asset)| {
                    !gone.contains(name) && needs(&asset.path).iter().any(|path| same(path))
                });
                if !still && !used.contains(part.as_str()) && !gone.contains(part) {
                    gone.push(part.clone());
                }
            }
        }
        self.editor.edit_live("Remove File", token, |tx| {
            for name in &gone {
                tx.put_asset(name, None);
            }
            Ok(())
        })
    }

    /// Gives one of [`Self::other_files`] another name. Scripts have to use that one then.
    pub fn rename_file(&mut self, name: &str, to: &str, token: u64) -> Result<(), EditError> {
        if name == to {
            return Ok(());
        }
        if !self.other_files().iter().any(|file| file.name == name) {
            return refuse(format!("something in the level uses `{name}`"));
        }
        let table = &self.editor.level().assets;
        if table.contains_key(to) {
            return refuse(format!("there is a file `{to}` in the level already"));
        }
        let asset = table[name].clone();
        self.editor.edit_live("Rename File", token, |tx| {
            tx.put_asset(name, None);
            tx.put_asset(to, Some(asset));
            Ok(())
        })
    }

    /// Place a model, an effect, a decal, a sound or a cutscene of the project folder as a new object, and
    /// select it. This is what happens when a file is dropped into the view. A sound bank
    /// plays its first event.
    pub fn place(&mut self, path: &str, at: DVec3) -> Result<u64, EditError> {
        let (asset, new) = self.wanted(path)?;
        let mut components = Components::default();
        match kind_of(path) {
            Some(AssetKind::Model) => {
                components.model = Some(live_link::level_document::Model::new(asset));
            }
            Some(kind @ (AssetKind::Sound | AssetKind::SoundBank)) => {
                let event = match kind {
                    AssetKind::Sound => None,
                    _ => match self.events_of(path)?.into_iter().next() {
                        None => return refuse(format!("`{path}` has no events yet")),
                        first => first,
                    },
                };
                components.sound = Some(Sound {
                    asset,
                    event,
                    volume: 1.0,
                    pitch: 1.0,
                    range: 20.0,
                    looping: true,
                    autoplay: true,
                });
            }
            Some(AssetKind::Effect) => components.effect = Some(Effect::new(asset)),
            Some(AssetKind::Decal) => components.decal = Some(Decal::new(asset)),
            Some(AssetKind::Sequence) => components.sequence = Some(Sequence::new(asset)),
            _ => return refuse(format!("`{path}` cannot stand in a level by itself")),
        }
        let mut entity = Entity::new(title(path), components);
        entity.transform.translation = Vec3::from(at);
        self.editor.edit("Place", |tx| {
            for (name, asset) in new {
                tx.put_asset(&name, Some(asset));
            }
            let id = tx.new_id()?;
            tx.put_entity(id, Some(entity));
            tx.select([id]);
            Ok(id)
        })
    }

    /// The place on a surface under `cursor`: an object, the ground, or else
    /// the plane at height zero. `None` if the view looks away from all.
    pub fn surface(&self, viewport: &Viewport, cursor: [f64; 2]) -> Option<DVec3> {
        let mut reach = self.reach.lock().unwrap_or_else(PoisonError::into_inner);
        reach.update(&self.editor, &self.shapes);
        let near = Near {
            shapes: &self.shapes,
            reach: &reach,
        };
        viewport.surface(&self.editor, &near, cursor)
    }

    // --- Large ground ------------------------------------------------------

    /// Give the level flat ground of so many tiles along each side, with one point for each metre.
    /// Its heights, layers and holes get a file of their own next to the level.
    pub fn create_land(&mut self, tiles: usize) -> Result<(), EditError> {
        if self.editor.level().terrain.is_some() {
            return refuse("the level has ground already");
        }
        let land = Land::flat(tiles, 0).map_err(EditError::Refused)?;
        let path = self.land_path(&self.path)?;
        let (land, asset) = self.write_land(&land, &path)?;
        let table = &self.editor.level().assets;
        let name = free_name(&path, |name| table.contains_key(name));
        let mut terrain = Terrain::flat((tiles * TILE) as f32);
        terrain.file = Some(name.clone());
        terrain.land = Some(land.clone());
        self.editor.edit("Create Large Ground", |tx| {
            tx.put_asset(&name, Some(asset));
            *tx.terrain() = Some(terrain);
            Ok(())
        })?;
        self.land = Some(land);
        Ok(())
    }

    /// Prepares to read the heights of the ground from a picture. With more points than ground in the
    /// level itself can have, it becomes large ground. Without any, it gets one metre for each point.
    pub fn heights_from(&self, picture: &Path, range: heights::Range) -> heights::Import {
        // One that nobody waits for any more may still be on its way.
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("heights-{}-{count}.land", std::process::id());
        heights::Import {
            picture: picture.to_owned(),
            range,
            terrain: self.editor.level().terrain.clone(),
            scratch: self.root.join(asset_db::catalog::FOLDER).join(name),
            revision: self.editor.revision(),
        }
    }

    /// Goes on with the heights that were read, unless the level has changed since.
    pub fn take_heights(&mut self, new: heights::Imported) -> Result<(), EditError> {
        if new.revision != self.editor.revision() {
            return refuse("the level has changed since. Import the heights again");
        }
        let mut terrain = new.terrain;
        let grows = terrain
            .file
            .is_none()
            .then(|| terrain.land.take())
            .flatten();
        let mut file = None;
        if let Some(land) = grows {
            let path = self.land_path(&self.path)?;
            let (land, asset) = self.write_land(&land, &path)?;
            let table = &self.editor.level().assets;
            let name = free_name(&path, |name| table.contains_key(name));
            terrain.file = Some(name.clone());
            terrain.land = Some(land.clone());
            self.land = Some(land);
            file = Some((name, asset));
        }
        self.editor.edit("Import Heights", |tx| {
            if let Some((name, asset)) = file {
                tx.put_asset(&name, Some(asset));
            }
            *tx.terrain() = Some(terrain);
            Ok(())
        })
    }

    /// Prepares to write the heights of the ground as they are now.
    pub fn heights_to(
        &self,
        picture: &Path,
        range: heights::Range,
    ) -> Result<heights::Export, EditError> {
        let Some(terrain) = self.editor.level().terrain.clone() else {
            return refuse("the level has no ground");
        };
        Ok(heights::Export {
            picture: picture.to_owned(),
            range,
            terrain,
        })
    }

    /// A free place for the ground of a level, next to it.
    fn land_path(&self, level: &Path) -> Result<String, EditError> {
        let inside = level.strip_prefix(&self.root).ok();
        let inside = inside.and_then(|path| path.with_extension("").to_str().map(str::to_owned));
        let Some(stem) = inside else {
            return refuse(format!("{} is not in the project", level.display()));
        };
        // Asset paths are the same on every system.
        let stem = stem.replace(std::path::MAIN_SEPARATOR, "/");
        let stem = stem.strip_suffix(".level").unwrap_or(&stem);
        let names = (1..).map(|n| match n {
            1 => format!("{stem}.land"),
            _ => format!("{stem}_{n}.land"),
        });
        let taken = |path: &String| {
            let mut assets = self.editor.level().assets.values();
            self.root.join(path).symlink_metadata().is_ok()
                || assets.any(|asset| asset.path.eq_ignore_ascii_case(path))
        };
        let mut free = names.skip_while(taken);
        Ok(free.next().unwrap_or_default())
    }

    /// Writes a land beside its place first, so that there is a whole file at any time. Steps of
    /// the history go on with the old one, which is gone once they are.
    fn write_land(&mut self, land: &Land, path: &str) -> Result<(Land, Asset), EditError> {
        let full = resolve_under_root(&self.root, "level", path);
        let full = full.map_err(|e| EditError::Refused(e.to_string()))?;
        let part = full.with_extension("land.part");
        let written = land.save(&part).and_then(|()| {
            std::fs::rename(&part, &full).map_err(|e| e.to_string())?;
            Land::open(&full)
        });
        let written = written.map_err(|error| {
            // Nothing to do if this fails as well.
            let _ = std::fs::remove_file(&part);
            wrong(path, &error)
        })?;
        let asset = self.files.entry(AssetKind::Ground, path);
        Ok((written, asset.map_err(EditError::Refused)?))
    }

    /// Writes large ground if it is not in its file as it is. Another level gets another file.
    fn save_land(&mut self, level: &mut LevelDocument, path: &Path) -> Result<(), EditError> {
        let Some(terrain) = &mut level.terrain else {
            return Ok(());
        };
        let (Some(name), Some(land)) = (&terrain.file, &terrain.land) else {
            return Ok(());
        };
        let Some(asset) = level.assets.get_mut(name) else {
            return Ok(());
        };
        let moves = path != self.path && self.path.symlink_metadata().is_ok();
        if !moves && self.land.as_ref() == Some(land) {
            return Ok(());
        }
        let file = if moves {
            self.land_path(path)?
        } else {
            asset.path.clone()
        };
        *asset = self.write_land(land, &file)?.1;
        self.land = Some(land.clone());
        Ok(())
    }

    // --- Saving and playing ------------------------------------------------

    /// The level with the table made true for the files as they are now, and
    /// what is wrong with those that cannot be read. A file that changed may
    /// need others that the level did not have.
    fn current(&mut self) -> (LevelDocument, Vec<String>) {
        self.editor.cancel_live();
        let mut level = self.editor.level().clone();
        let mut problems = Vec::new();
        let mut changed = Vec::new();
        for (name, asset) in &mut level.assets {
            match self.files.entry(asset.kind, &asset.path) {
                Ok(now) if now == *asset => {}
                Ok(now) => {
                    changed.push((name.clone(), now.kind, now.path.clone()));
                    *asset = now;
                }
                Err(problem) => problems.push(format!("asset `{name}`: {problem}")),
            }
        }
        for (name, kind, path) in changed {
            let added = self.needs(kind, &path).map_err(|e| e.to_string());
            let added = added.and_then(|files| {
                for (kind, path) in files {
                    let table = &mut level.assets;
                    if !(table.values()).any(|asset| asset.path.eq_ignore_ascii_case(&path)) {
                        let asset = self.files.entry(kind, &path)?;
                        table.insert(free_name(&path, |name| table.contains_key(name)), asset);
                    }
                }
                Ok(())
            });
            if let Err(problem) = added {
                problems.push(format!("asset `{name}`: {problem}"));
            }
        }
        (level, problems)
    }

    /// Save the level. Missing asset files do not keep it from being saved.
    /// If another program changed the level file, this is refused unless
    /// `replace` says that its changes may go.
    pub fn save(&mut self, replace: bool) -> Result<(), EditError> {
        self.finish_saving();
        if !replace && self.changed_outside() {
            return refuse(format!(
                "{} was changed by another program since it was opened",
                self.path.display()
            ));
        }
        let path = self.path.clone();
        // What a script does counts as saved in another way.
        match self.beside && !self.editor.grouping() {
            true => self.write_beside(&path),
            false => self.write(&path),
        }
    }

    /// Whether [`Self::save`] only begins, and a thread waits for the disk, which can take a
    /// second. [`Self::take_saved`] tells the rest, and the level counts as changed until then.
    /// Whatever needs the file waits for the thread.
    pub fn save_beside(&mut self, beside: bool) {
        self.beside = beside;
    }

    /// Whether the level is on its way to the disk.
    pub fn is_saving(&self) -> bool {
        self.writing.is_some()
    }

    /// Waits until the level is on the disk, if it is on its way there.
    pub fn finish_saving(&mut self) {
        let Some(mut writing) = self.writing.take() else {
            return;
        };
        let done = writing.thread.take().map(JoinHandle::join);
        let done = match done {
            Some(Ok(done)) => done.map_err(EditError::from),
            _ => refuse(format!("{}: writing it broke off", writing.path.display())),
        };
        self.editor.end_saving(done.is_ok().then_some(writing.step));
        self.written = Some(done.map(|file| self.file = file));
    }

    /// What became of a level that was saved beside the window, once.
    pub fn take_saved(&mut self) -> Option<Result<(), EditError>> {
        let thread = self.writing.as_ref().and_then(|w| w.thread.as_ref());
        if thread.is_some_and(JoinHandle::is_finished) {
            self.finish_saving();
        }
        self.written.take()
    }

    /// Save the level as another file and go on with that one. It has to stay
    /// in the project, because asset paths start there.
    pub fn save_as(&mut self, path: &Path, replace: bool) -> Result<(), EditError> {
        self.finish_saving();
        let there = path.symlink_metadata().is_ok();
        if there && !replace {
            return refuse(format!("{} is already there", path.display()));
        }
        let shown = |e: std::io::Error| EditError::Refused(format!("{}: {e}", path.display()));
        let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
        let folder = folder.unwrap_or(Path::new("."));
        let folder = folder.canonicalize().map_err(shown)?;
        let Some(name) = path.file_name() else {
            return refuse(format!("{} is no file name", path.display()));
        };
        let path = folder.join(name);
        if Project::root_of(&path) != self.root {
            return refuse(format!(
                "a level of this project belongs into {}",
                self.path.parent().unwrap_or(&self.root).display()
            ));
        }
        self.write(&path)
    }

    fn write(&mut self, path: &Path) -> Result<(), EditError> {
        let (mut level, _) = self.current();
        self.save_land(&mut level, path)?;
        level.save_to_path(path)?;
        self.path = path.to_path_buf();
        self.file = Stamp::of(path);
        self.editor.refresh_assets(level.assets);
        self.editor.mark_saved();
        Ok(())
    }

    fn write_beside(&mut self, path: &Path) -> Result<(), EditError> {
        let (mut level, _) = self.current();
        self.save_land(&mut level, path)?;
        let text = level.to_text()?;
        let file = path.to_path_buf();
        let thread = threads::spawn_beside("save level", move || {
            write_level(&file, &text)?;
            Ok(Stamp::of(&file))
        });
        let Ok(thread) = thread else {
            return self.write(path);
        };
        self.editor.refresh_assets(level.assets);
        self.writing = Some(Writing {
            path: path.to_path_buf(),
            step: self.editor.begin_saving(),
            thread: Some(thread),
        });
        Ok(())
    }

    /// Goes on after files of the project were moved, and maybe the level with them. `new_path`
    /// says where a file is now. The steps to undo stay.
    ///
    /// `false` if that cannot be done, because the level has unsaved changes or its file has
    /// changed in other ways as well. Nothing has happened then, and the level can be read again.
    pub fn follow(&mut self, new_path: &dyn Fn(&str) -> Option<String>) -> Result<bool, EditError> {
        self.finish_saving();
        if self.editor.is_dirty() {
            return Ok(false);
        }
        let old = self.path.strip_prefix(&self.root).ok();
        let old = old.and_then(Path::to_str);
        let old = old.map(|path| path.replace(std::path::MAIN_SEPARATOR, "/"));
        let path = match old.and_then(|old| new_path(&old)) {
            Some(new) => self.root.join(new),
            None => self.path.clone(),
        };
        if Project::root_of(&path) != self.root {
            return Ok(false);
        }
        let file = Stamp::of(&path);
        let now = LevelDocument::load_from_path(&path)?;
        if !self.editor.follow(&now, new_path) {
            return Ok(false);
        }
        self.path = path;
        self.file = file;
        Ok(true)
    }

    /// What large ground has that its file does not have, for somebody who opens that file. `None` if
    /// it is all there.
    pub fn tell_ground(&self) -> Option<Result<Vec<u8>, String>> {
        let terrain = self.editor.level().terrain.as_ref()?;
        terrain.land.as_ref()?.tell(self.land.as_ref())
    }

    /// Read the level file again and forget all changes and steps.
    pub fn reload(&mut self) -> Result<(), EditError> {
        self.finish_saving();
        let file = Stamp::of(&self.path);
        self.go_on_with(LevelDocument::load_from_path(&self.path)?, None)?;
        self.file = file;
        Ok(())
    }

    /// Goes on with another state of the level, which somebody else works on. Steps are forgotten,
    /// and files that are read already are kept. `ground` is what [`Self::tell_ground`] gave there.
    pub fn go_on_with(
        &mut self,
        mut level: LevelDocument,
        ground: Option<&[u8]>,
    ) -> Result<(), EditError> {
        self.finish_saving();
        let land = match ground {
            None => open_land(&self.root, &mut level),
            Some(told) => {
                let root = &self.root;
                let known = level.clone();
                let file = move || {
                    let mut known = known;
                    open_land(root, &mut known)?.ok_or_else(|| "the level has no land".to_owned())
                };
                let land = Land::from_told(told, file).map_err(EditError::Refused)?;
                if let Some(terrain) = &mut level.terrain {
                    terrain.land = Some(land.clone());
                }
                Ok(Some(land))
            }
        };
        self.editor = LevelEditor::new(level)?;
        self.land_problem = land.as_ref().err().cloned();
        self.land = land.unwrap_or_default();
        Ok(())
    }

    /// Play the level as it is now, saved or not. The editor and the file stay
    /// as they are, whatever happens in the game.
    pub fn play(&mut self, options: GameOptions) -> Result<Game, String> {
        Game::new(self.to_play()?, options)
    }

    /// All reasons why the game would not load the level as it is now. It reads every file for that.
    pub fn refused_by_game(&mut self) -> Vec<String> {
        let name = self.path.file_stem().and_then(|name| name.to_str());
        let name = name.unwrap_or_default().to_owned();
        let checked = self.to_play().and_then(|project| project.check(&name));
        let said = checked.err().unwrap_or_default();
        let level = format!("level `{name}`: ");
        let lines = said.lines().filter(|line| !line.trim().is_empty());
        lines
            .map(|line| line.strip_prefix(&level).unwrap_or(line).to_owned())
            .collect()
    }

    /// What [`Self::play`] plays, for somebody who starts the game themselves.
    pub fn to_play(&mut self) -> Result<Project, String> {
        self.finish_saving();
        let (level, problems) = self.current();
        if !problems.is_empty() {
            return Err(problems.join("\n"));
        }
        let mut project = Project::with_document(&self.path, level)?;
        project.known = self.files.known();
        Ok(project)
    }
}

/// "props/Old chair-2.glb" becomes "Old chair-2".
fn title(path: &str) -> &str {
    let name = path.rsplit_once('/').map_or(path, |(_, name)| name);
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// A name for the asset table, close to that of the file.
fn free_name(path: &str, taken: impl Fn(&str) -> bool) -> String {
    let mut name: String = title(path)
        .chars()
        .map(|c| match c {
            'a'..='z' | '0'..='9' | '-' => c,
            'A'..='Z' => c.to_ascii_lowercase(),
            _ => '_',
        })
        .take(48)
        .collect();
    if !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        name.insert(0, '_');
    }
    let numbered = |n: u32| {
        if n == 1 {
            name.clone()
        } else {
            format!("{name}_{n}")
        }
    };
    (1..)
        .map(numbered)
        .find(|name| !taken(name))
        .unwrap_or_else(|| name.clone())
}
