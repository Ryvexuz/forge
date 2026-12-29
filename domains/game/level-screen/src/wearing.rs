//! The materials of nodes of the level, in the 3D view while it is edited and in the game that runs
//! in its place. What is open in a panel counts before it is saved.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use effect_screen::{Pictures, read_picture};
use game_editor::level_edit::{Has, LevelEditor, State};
use game_editor::session::Session;
use game_runtime::world::{
    GroundPicture, LaidMaterial, LoadedMaterial, ShownDress, ShownModel, materials_named,
};
use live_link::level_document::AssetKind;
use material_screen::{MaterialScreen, Materials, placed, read_material};
use materials::{MaterialDef, MaterialFile};
use studio_ui::Context;

use crate::beside::{Beside, Editor};
use crate::inspector::asset_path;

/// Where one of the files comes from that a material was made of.
#[derive(Clone)]
enum Source {
    File(Arc<MaterialFile>),
    /// Its panel, saved or not.
    Panel(u64),
}

impl Source {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::File(a), Self::File(b)) => Arc::ptr_eq(a, b),
            (Self::Panel(a), Self::Panel(b)) => a == b,
            _ => false,
        }
    }
}

struct Known {
    /// The material and all that it is an instance of.
    sources: Vec<(String, Source)>,
    /// `None` if something is wrong with it.
    loaded: Option<Arc<LoadedMaterial>>,
}

type Shown = BTreeMap<String, Arc<gpu::scene::PictureFile>>;

pub struct Wearing {
    files: Materials,
    pictures: Pictures,
    /// By the path of the material, those that something in the level wears or may wear.
    known: BTreeMap<String, Known>,
    /// The paths of those, and the level that they are of and whether a game ran.
    paths: BTreeSet<String>,
    of: Option<(State, bool)>,
    /// The pictures of all of them, by path.
    shown: Shown,
    /// Grows with each change of `shown` or `known`.
    changes: u64,
    problems: Vec<String>,
    /// What the running game has, by the path of the material.
    played: Option<BTreeMap<String, Vec<(String, Source)>>>,
}

/// What came of looking for the files of a material.
enum Chain {
    Whole(Box<MaterialDef>, Vec<(String, Source)>),
    Waits,
    /// The level lists what is wrong with its files.
    Wrong,
}

impl Wearing {
    pub fn new(root: &std::path::Path) -> Self {
        Self {
            files: Materials::new(root, read_material),
            pictures: Pictures::new(root, read_picture),
            known: BTreeMap::new(),
            paths: BTreeSet::new(),
            of: None,
            shown: BTreeMap::new(),
            changes: 0,
            problems: Vec::new(),
            played: None,
        }
    }

    /// Read files again that other programs changed.
    pub fn refresh(&mut self) {
        self.files.refresh();
        self.pictures.refresh();
    }

    /// Grows whenever a new picture of the level would look different.
    pub fn changes(&self) -> u64 {
        self.changes
    }

    /// The materials by the paths of their files.
    pub fn loaded(&self) -> impl Iterator<Item = (&str, &Arc<LoadedMaterial>)> {
        let known = self.known.iter();
        known.filter_map(|(path, known)| Some((path.as_str(), known.loaded.as_ref()?)))
    }

    /// What a layer of the ground wears, once its pictures have been read.
    pub fn laid(&self, path: &str) -> Option<LaidMaterial<'_>> {
        let material = self.known.get(path)?.loaded.as_ref()?;
        material.laid(|path| self.picture(path).map(GroundPicture::Read))
    }

    /// A picture that one of [`Self::loaded`] names, once it has been read.
    pub fn picture(&self, path: &str) -> Option<&Arc<gpu::scene::PictureFile>> {
        self.shown.get(path)
    }

    /// What is wrong with materials, each time it is noticed.
    pub fn take_problems(&mut self) -> Vec<String> {
        std::mem::take(&mut self.problems)
    }

    /// The parameters that a cutscene can change on an object, with how many numbers they have and
    /// what they are.
    pub fn parameters(&self, session: &Session, id: u64) -> BTreeMap<String, Vec<f32>> {
        let editor = &session.editor;
        let worn = editor.model(id).into_iter();
        let worn = worn.flat_map(|model| model.materials.values());
        let mut found = BTreeMap::new();
        for asset in worn {
            let known = self.known.get(&asset_path(editor.level(), asset));
            let loaded = known.and_then(|known| known.loaded.as_ref());
            for parameter in loaded.iter().flat_map(|loaded| &loaded.def.parameters) {
                let numbers = parameter.kind.numbers();
                if !numbers.is_empty() {
                    let numbers = numbers.to_vec();
                    found.entry(parameter.name.clone()).or_insert(numbers);
                }
            }
        }
        found
    }

    /// Puts the materials of the level onto the models of a picture of it.
    pub fn dress<'a>(&'a self, session: &Session, models: &mut [ShownModel<'a>]) {
        let editor = &session.editor;
        let things = &editor.laid().things;
        for shown in models {
            // Roads and what stands along paths are no objects.
            let (file, materials) = match editor.model(shown.entity) {
                Some(model) => (&model.asset, &model.materials),
                None => {
                    let found = things.binary_search_by_key(&shown.entity, |thing| thing.id);
                    let thing = found.ok().map(|at| &things[at]);
                    match thing.and_then(|thing| Some((thing.model.as_ref()?, &thing.materials))) {
                        Some(known) => known,
                        None => continue,
                    }
                }
            };
            let values = editor.given(shown.entity);
            for (part, asset) in materials {
                let path = asset_path(editor.level(), asset);
                let Some((path, _)) = self.known.get_key_value(&path) else {
                    continue;
                };
                let dress = |part| ShownDress {
                    part,
                    material: path.as_str(),
                    values: values.to_vec(),
                };
                if part.is_empty() {
                    shown.dresses.push(dress(None));
                } else if let Some(file) = session.model(file) {
                    let parts = materials_named(file, part);
                    shown.dresses.extend(parts.map(|part| dress(Some(part))));
                }
            }
        }
    }

    /// Follow the level. While a game runs, every material that a script may use counts.
    pub fn update(&mut self, ctx: &Context, session: &Session, beside: &Beside, plays: bool) {
        self.files.update();
        self.pictures.update();
        let of = (session.editor.state(), plays);
        let before = self.of.replace(of);
        // Nothing wears anything else because it was moved.
        let same = |(state, played)| played == plays && session.editor.moved_since(state).is_some();
        if before != Some(of) && !before.is_some_and(same) {
            self.paths = worn(&session.editor, plays);
        }
        let paths = std::mem::take(&mut self.paths);
        self.learn(ctx, beside, &paths);
        self.paths = paths;
        if !plays {
            self.played = None;
        } else if self.played.is_none() {
            // The game read what is in the files.
            let known = self.known.iter();
            let files = known.filter(|(_, known)| {
                known
                    .sources
                    .iter()
                    .all(|(_, s)| matches!(s, Source::File(_)))
            });
            self.played = Some(
                files
                    .map(|(path, known)| (path.clone(), known.sources.clone()))
                    .collect(),
            );
        }
    }

    /// Materials that are not as the running game read them, by the names that the level has for
    /// them, once all of their pictures are there.
    pub fn changed(&self, session: &Session) -> BTreeMap<String, (Arc<LoadedMaterial>, Shown)> {
        let Some(played) = &self.played else {
            return BTreeMap::new();
        };
        let assets = session.editor.level().assets.iter();
        let changed = assets.filter_map(|(name, asset)| {
            let known = self.known.get(&asset.path)?;
            let same = |before: &Vec<(String, Source)>| {
                before.len() == known.sources.len()
                    && (before.iter().zip(&known.sources))
                        .all(|((a, one), (b, other))| a == b && one.same(other))
            };
            if played.get(&asset.path).is_some_and(same) {
                return None;
            }
            let loaded = known.loaded.clone()?;
            let files = loaded.pictures.iter().flatten();
            let pictures = files.map(|file| Some((file.clone(), self.shown.get(file)?.clone())));
            let pictures = pictures.collect::<Option<Shown>>()?;
            Some((name.clone(), (loaded, pictures)))
        });
        changed.collect()
    }

    /// Whether a known material still comes from the same files and panels. Then so does all that it
    /// is an instance of.
    fn is_current(&mut self, ctx: &Context, beside: &Beside, path: &str) -> bool {
        let Some(known) = self.known.get(path) else {
            return false;
        };
        let files = &mut self.files;
        known.sources.iter().all(|(path, source)| {
            let now = match panel(beside, path) {
                Some(panel) => Source::Panel(panel.revision()),
                None => match files.get(ctx, path) {
                    Some(Ok(file)) => Source::File(file),
                    _ => return false,
                },
            };
            now.same(source)
        })
    }

    /// The nodes of a material with the values of all its instances.
    fn chain(&mut self, ctx: &Context, beside: &Beside, path: &str) -> Chain {
        let mut sources = Vec::new();
        let mut waits = false;
        let files = &mut self.files;
        let mut read = |path: &str| -> Result<MaterialFile, String> {
            if let Some(panel) = panel(beside, path) {
                let source = Source::Panel(panel.revision());
                sources.push((path.to_owned(), source));
                return placed(panel.material().clone(), path);
            }
            match files.get(ctx, path) {
                Some(Ok(file)) => {
                    sources.push((path.to_owned(), Source::File(file.clone())));
                    Ok((*file).clone())
                }
                Some(Err(error)) => Err(error),
                None => {
                    waits = true;
                    Err("is still being read".to_owned())
                }
            }
        };
        let whole = read(path).and_then(|file| file.unfold(&mut read));
        match whole {
            Ok((whole, _)) => Chain::Whole(Box::new(whole), sources),
            Err(_) if waits => Chain::Waits,
            Err(_) => Chain::Wrong,
        }
    }

    fn learn(&mut self, ctx: &Context, beside: &Beside, paths: &BTreeSet<String>) {
        let before = self.known.len();
        self.known.retain(|path, _| paths.contains(path));
        let mut changed = self.known.len() != before;
        for path in paths {
            if self.is_current(ctx, beside, path) {
                continue;
            }
            let (whole, sources) = match self.chain(ctx, beside, path) {
                Chain::Whole(whole, sources) => (*whole, sources),
                Chain::Waits => continue,
                Chain::Wrong => {
                    changed |= self.known.remove(path).is_some();
                    continue;
                }
            };
            let known = self.known.get(path);
            let same = known.is_some_and(|known| {
                known.sources.len() == sources.len()
                    && (known.sources.iter().zip(&sources))
                        .all(|((a, one), (b, other))| a == b && one.same(other))
            });
            if same {
                continue;
            }
            // Numbers of something that is being edited should not need another shader.
            let live = sources.iter().any(|(_, s)| matches!(s, Source::Panel(_)));
            let loaded = match LoadedMaterial::new(whole, live, |path| Ok(path.to_owned())) {
                Ok(loaded) => Some(Arc::new(loaded)),
                // The panel says it, and what was right before stays.
                Err(_) if live => known.and_then(|known| known.loaded.clone()),
                Err(fault) => {
                    self.problems.push(format!("{path}: {fault}"));
                    None
                }
            };
            self.known.insert(path.clone(), Known { sources, loaded });
            changed = true;
        }

        let loaded = self.known.values().filter_map(|k| k.loaded.as_ref());
        let files: BTreeSet<&String> = loaded.flat_map(|l| l.pictures.iter().flatten()).collect();
        let mut shown = BTreeMap::new();
        for file in files {
            if let Some(Ok(picture)) = self.pictures.get(ctx, file) {
                shown.insert(file.clone(), picture);
            }
        }
        let same = shown.len() == self.shown.len()
            && (shown.iter().zip(&self.shown))
                .all(|((a, one), (b, other))| a == b && Arc::ptr_eq(one, other));
        if changed || !same {
            self.shown = shown;
            self.changes += 1;
        }
    }
}

/// The files of all materials that something in the level wears, or in a game may wear.
fn worn(editor: &LevelEditor, plays: bool) -> BTreeSet<String> {
    let level = editor.level();
    if plays {
        let assets = level.assets.values();
        let all = assets.filter(|asset| asset.kind == AssetKind::Material);
        return all.map(|asset| asset.path.clone()).collect();
    }
    let roll = editor.roll();
    let models = roll.with(Has::MODEL);
    let models = models.filter_map(|one| editor.model(one.id));
    let worn = models.flat_map(|model| model.materials.values());
    let ground = level.terrain.iter().flat_map(|terrain| &terrain.layers);
    let worn = worn.chain(ground.filter_map(|layer| layer.material.as_ref()));
    let things = editor.laid().things.iter();
    let worn = worn.chain(things.flat_map(|thing| thing.materials.values()));
    // Thousands of things wear the same few.
    let names: BTreeSet<&String> = worn.collect();
    names
        .into_iter()
        .map(|asset| asset_path(level, asset))
        .collect()
}

/// The panel of a material, if it is open.
fn panel<'a>(beside: &'a Beside, path: &str) -> Option<&'a MaterialScreen> {
    match beside.get(path) {
        Some(Editor::Material(panel)) => Some(panel),
        _ => None,
    }
}
