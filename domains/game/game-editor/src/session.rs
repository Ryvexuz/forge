//! A level file that is open in the editor: the level, what its files look
//! like, and playing it without saving. It draws nothing and knows no toolkit.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use animation_core::graph_def::GraphDef;
use asset_db::catalog::{gltf_json, resolve_uri};
use foundation::json::JsonValue;
use foundation::vec::{DVec3, Vec3};
use game_runtime::world::{Game, GameOptions, Model, Project};
use live_link::level_document::{
    Asset, AssetKind, Components, Effect, Entity, LevelDocument, Sound,
};
use vfx::EffectDef;

use crate::level_edit::{EditError, LevelEditor, ModelShapes, Viewport};

mod files;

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

    fn with(path: PathBuf, level: LevelDocument, file: Option<Stamp>) -> Result<Self, EditError> {
        let root = Project::root_of(&path).to_path_buf();
        Ok(Self {
            editor: LevelEditor::new(level)?,
            files: Files::new(root.clone()),
            shapes: ModelShapes::default(),
            path,
            root,
            file,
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
        let LevelDocument { assets, world, .. } = self.editor.level();
        let sky = world.sky.texture.as_ref();
        let sky = sky.and_then(|name| Some(assets.get(name)?.path.as_str()));
        let changed = self.files.update(assets, sky);
        let models = assets.iter().filter(|(_, a)| a.kind == AssetKind::Model);
        let shapes: BTreeMap<_, _> = models
            .filter_map(|(name, asset)| {
                let shape = self.files.model(&asset.path)?.shape.clone()?;
                Some((name.clone(), shape))
            })
            .collect();
        self.shapes = ModelShapes(shapes);
        changed
    }

    /// How many models are still being read.
    pub fn loading(&self) -> usize {
        self.files.loading()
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

    /// The models that are read, by asset name.
    pub fn models(&self) -> impl Iterator<Item = (&str, &Arc<Model>)> + Clone {
        let models = self.editor.level().assets.iter();
        models
            .filter(|(_, asset)| asset.kind == AssetKind::Model)
            .filter_map(|(name, asset)| {
                Some((name.as_str(), &self.files.model(&asset.path)?.model))
            })
    }

    /// The file with the picture of the sky, if the level has one and it is
    /// read.
    pub fn sky(&self) -> Option<&Arc<[u8]>> {
        self.files.sky()
    }

    /// Files of the level that are missing or unusable, by asset name.
    pub fn problems(&self) -> Vec<(&str, &str)> {
        (self.editor.level().assets.iter())
            .filter_map(|(name, asset)| Some((name.as_str(), self.files.problem(&asset.path)?)))
            .collect()
    }

    /// Whether another program changed or removed the level file.
    pub fn changed_outside(&self) -> bool {
        Stamp::of(&self.path) != self.file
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
        match kind {
            AssetKind::Model => paths.extend(self.parts_of(path)?),
            AssetKind::Animation => {
                for file in self.files_of_graph(path)? {
                    let parts = self.parts_of(&file)?;
                    paths.push((AssetKind::Model, file));
                    paths.extend(parts);
                }
            }
            AssetKind::Effect => {
                let effect = self.text_of(kind, path)?;
                let effect = EffectDef::from_json(&effect);
                let effect = effect.map_err(|e| wrong(path, &e))?;
                for file in effect.pictures() {
                    paths.push((AssetKind::Texture, part(path, file, AssetKind::Texture)?));
                }
            }
            _ => {}
        }
        let mut seen = std::collections::BTreeSet::new();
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

    /// The models that an animation graph takes clips from.
    fn files_of_graph(&self, path: &str) -> Result<Vec<String>, EditError> {
        let text = self.text_of(AssetKind::Animation, path)?;
        let graph = GraphDef::from_json(&text).map_err(|e| wrong(path, &e))?;
        let files = graph.clips.iter().filter_map(|clip| clip.file.as_ref());
        let files = files.map(|file| part(path, file, AssetKind::Model));
        files.collect()
    }

    fn text_of(&self, kind: AssetKind, path: &str) -> Result<String, EditError> {
        let bytes = Asset::from_file(&self.root, kind, path)?.read(&self.root)?;
        String::from_utf8(bytes).map_err(|e| wrong(path, &e))
    }

    /// The buffers and pictures of a glTF file.
    fn parts_of(&self, path: &str) -> Result<Vec<(AssetKind, String)>, EditError> {
        if path.ends_with(".glb") && self.files.model(path).is_some_and(|m| m.alone.is_some()) {
            return Ok(Vec::new());
        }
        let asset = Asset::from_file(&self.root, AssetKind::Model, path)?;
        let json = gltf_json(path, &asset.read(&self.root)?).map_err(EditError::Refused)?;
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

    /// Place a model, an effect or a sound of the project folder as a new object, and
    /// select it. This is what happens when a file is dropped into the view.
    pub fn place(&mut self, path: &str, at: DVec3) -> Result<u64, EditError> {
        let (asset, new) = self.wanted(path)?;
        let mut components = Components::default();
        match kind_of(path) {
            Some(AssetKind::Model) => {
                components.model = Some(live_link::level_document::Model {
                    asset,
                    animation: None,
                });
            }
            Some(AssetKind::Sound) => {
                components.sound = Some(Sound {
                    asset,
                    event: None,
                    volume: 1.0,
                    pitch: 1.0,
                    range: 20.0,
                    looping: true,
                    autoplay: true,
                });
            }
            Some(AssetKind::Effect) => components.effect = Some(Effect::new(asset)),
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
        viewport.surface(&self.editor, &self.shapes, cursor)
    }

    // --- Saving and playing ------------------------------------------------

    /// The level with the table made true for the files as they are now, and
    /// what is wrong with those that cannot be read.
    fn current(&mut self) -> (LevelDocument, Vec<String>) {
        self.editor.cancel_live();
        let mut level = self.editor.level().clone();
        let mut problems = Vec::new();
        for (name, asset) in &mut level.assets {
            match self.files.entry(asset.kind, &asset.path) {
                Ok(now) => *asset = now,
                Err(problem) => problems.push(format!("asset `{name}`: {problem}")),
            }
        }
        (level, problems)
    }

    /// Save the level. Missing asset files do not keep it from being saved.
    /// If another program changed the level file, this is refused unless
    /// `replace` says that its changes may go.
    pub fn save(&mut self, replace: bool) -> Result<(), EditError> {
        if !replace && self.changed_outside() {
            return refuse(format!(
                "{} was changed by another program since it was opened",
                self.path.display()
            ));
        }
        let path = self.path.clone();
        self.write(&path)
    }

    /// Save the level as another file and go on with that one. It has to stay
    /// in the project, because asset paths start there.
    pub fn save_as(&mut self, path: &Path, replace: bool) -> Result<(), EditError> {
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
        let (level, _) = self.current();
        level.save_to_path(path)?;
        self.path = path.to_path_buf();
        self.file = Stamp::of(path);
        self.editor.refresh_assets(level.assets);
        self.editor.mark_saved();
        Ok(())
    }

    /// Read the level file again and forget all changes and steps.
    pub fn reload(&mut self) -> Result<(), EditError> {
        let file = Stamp::of(&self.path);
        self.editor = LevelEditor::new(LevelDocument::load_from_path(&self.path)?)?;
        self.file = file;
        Ok(())
    }

    /// Play the level as it is now, saved or not. The editor and the file stay
    /// as they are, whatever happens in the game.
    pub fn play(&mut self, options: GameOptions) -> Result<Game, String> {
        let (level, problems) = self.current();
        if !problems.is_empty() {
            return Err(problems.join("\n"));
        }
        let mut project = Project::with_document(&self.path, level)?;
        project.known = self.files.known();
        Game::new(project, options)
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
