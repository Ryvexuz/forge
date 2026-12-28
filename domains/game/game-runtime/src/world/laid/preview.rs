//! What paths put into a level that is not running, for an editor to show it. It keeps what it
//! made, so that a path that changes does not make those of the others again.

use foundation::file_bytes::FileBytes;
use std::collections::BTreeMap;
use std::sync::Arc;

use foundation::transform::Transform;
use game_script::EntityId;
use live_link::curve::Way;
use live_link::level_document::{InRow, LevelDocument, Lies, Light, Path, Prefab, Terrain};
use live_link::relief::Relief;

use super::super::models::Model;
use super::super::project::side_by_side;
use super::{Laid, Lane, Laying, Room, place_of};

/// What an editor knows about a path that puts something into the level.
#[derive(Clone, Debug, PartialEq)]
pub struct PathInLevel {
    pub owner: EntityId,
    pub name: String,
    pub path: Path,
    pub place: Transform,
}

/// All paths of a level, and what else they depend on.
#[derive(Clone, Debug, Default)]
pub struct PathScene {
    pub paths: Vec<PathInLevel>,
    /// The ground with the roads in it.
    pub ground: Option<Arc<Terrain>>,
    /// Those that stand along paths, by name.
    pub prefabs: BTreeMap<String, Prefab>,
    /// The models that bend, by asset name, as far as they are read.
    pub models: BTreeMap<String, Arc<Model>>,
    /// The pictures of roads, by asset name, as far as they are read.
    pub pictures: BTreeMap<String, FileBytes>,
}

/// Something that a path put into the level: a piece of its road, or what stands along it.
#[derive(Clone, Debug)]
pub struct LaidThing {
    /// What has the path.
    pub owner: EntityId,
    /// The entity that it is while the level runs.
    pub id: EntityId,
    pub at: Transform,
    /// The name of its model, from the asset table or from [`ShownPaths::models`].
    pub model: Option<String>,
    /// Its materials, as [`live_link::level_document::Model::materials`].
    pub materials: BTreeMap<String, String>,
    pub light: Option<Light>,
}

#[derive(Clone, Debug, Default)]
pub struct ShownPaths {
    /// In ascending order of their ids.
    pub things: Vec<LaidThing>,
    /// Models that no file has.
    pub models: BTreeMap<String, Arc<Model>>,
    pub problems: Vec<String>,
}

/// Everything that the things of one path depend on.
struct Cause {
    path: PathInLevel,
    /// Only if something of it is on the ground.
    relief: Option<Arc<Relief>>,
    models: BTreeMap<String, Arc<Model>>,
    pictures: BTreeMap<String, FileBytes>,
    prefabs: BTreeMap<String, Prefab>,
}

struct Known {
    cause: Cause,
    shown: ShownPaths,
}

/// The things of all paths of a level as it is in the editor.
#[derive(Default)]
pub struct PathPreview {
    ground: Option<(Option<Arc<Terrain>>, Arc<Relief>)>,
    known: BTreeMap<EntityId, Known>,
}

fn same<T: ?Sized>(a: Option<&Arc<T>>, b: Option<&Arc<T>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

fn all_same<T>(
    a: &BTreeMap<String, T>,
    b: &BTreeMap<String, T>,
    same: impl Fn(&T, &T) -> bool,
) -> bool {
    a.len() == b.len()
        && (a.iter().zip(b)).all(|((a_name, a), (b_name, b))| a_name == b_name && same(a, b))
}

/// The same files count as equal, and not files with the same in them.
impl PartialEq for PathScene {
    fn eq(&self, other: &Self) -> bool {
        self.paths == other.paths
            && same(self.ground.as_ref(), other.ground.as_ref())
            && self.prefabs == other.prefabs
            && all_same(&self.models, &other.models, Arc::ptr_eq)
            && all_same(&self.pictures, &other.pictures, FileBytes::is)
    }
}

impl PartialEq for Cause {
    fn eq(&self, other: &Self) -> bool {
        same(self.relief.as_ref(), other.relief.as_ref())
            && self.path == other.path
            && all_same(&self.models, &other.models, Arc::ptr_eq)
            && all_same(&self.pictures, &other.pictures, FileBytes::is)
            && self.prefabs == other.prefabs
    }
}

fn part<T: Clone>(all: &BTreeMap<String, T>, names: &[&String]) -> BTreeMap<String, T> {
    let known = names.iter().filter_map(|&name| all.get_key_value(name));
    known.map(|(name, it)| (name.clone(), it.clone())).collect()
}

/// The models that bend, the pictures and the prefabs that a path needs.
fn needs(path: &Path) -> [Vec<&String>; 3] {
    let surface = path.road.as_ref().and_then(|road| road.surface.as_ref());
    let pictures = surface.into_iter().flat_map(|s| [&s.texture, &s.normal]);
    let bent = path.rows.iter().filter(|row| row.bend);
    let models = bent.filter_map(|row| match &row.what {
        InRow::Model(name) => Some(name),
        InRow::Prefab(_) => None,
    });
    let prefabs = path.rows.iter().filter_map(|row| match &row.what {
        InRow::Prefab(name) => Some(name),
        InRow::Model(_) => None,
    });
    [
        models.collect(),
        pictures.flatten().collect(),
        prefabs.collect(),
    ]
}

impl PathScene {
    /// Takes in a path and what it needs. `model` and `picture` know files by their asset names, as
    /// far as they are read.
    pub fn add<'a>(
        &mut self,
        path: PathInLevel,
        prefabs: &BTreeMap<String, Prefab>,
        model: impl Fn(&str) -> Option<&'a Arc<Model>>,
        picture: impl Fn(&str) -> Option<&'a FileBytes>,
    ) {
        let [models, pictures, copies] = needs(&path.path);
        for name in models {
            let known = model(name).map(|model| (name.clone(), model.clone()));
            self.models.extend(known);
        }
        for name in pictures {
            let known = picture(name).map(|picture| (name.clone(), picture.clone()));
            self.pictures.extend(known);
        }
        self.prefabs.extend(part(prefabs, &copies));
        self.paths.push(path);
    }
}

impl Cause {
    fn of(path: &PathInLevel, relief: &Arc<Relief>, scene: &PathScene) -> Self {
        let road = path.path.road.as_ref();
        let follows = road.is_some_and(|road| road.surface.is_some() && road.lies == Lies::Follow);
        let on_ground = follows || path.path.rows.iter().any(|row| row.ground);
        let [models, pictures, prefabs] = needs(&path.path);
        Self {
            relief: on_ground.then(|| relief.clone()),
            models: part(&scene.models, &models),
            pictures: part(&scene.pictures, &pictures),
            prefabs: part(&scene.prefabs, &prefabs),
            path: path.clone(),
        }
    }

    fn make(&self, relief: &Arc<Relief>) -> ShownPaths {
        let PathInLevel {
            owner,
            name,
            path,
            place,
        } = &self.path;
        let owner = *owner;
        let lane = Arc::new(Lane {
            owner,
            name: name.clone(),
            models: format!("{name} {owner}"),
            way: Way::new(path, *place),
            path: path.clone(),
            relief: relief.clone(),
        });
        let mut laying = Laying {
            document: LevelDocument {
                prefabs: self.prefabs.clone(),
                ..LevelDocument::new("")
            },
            laid: Laid::default(),
            room: Room::Level {
                entities: Vec::new(),
                used: Default::default(),
            },
        };
        let mut shown = ShownPaths::default();
        let named = |error: String| format!("the path of \"{name}\" ({owner}): {error}");
        if let Err(error) = laying.lane(&lane) {
            shown.problems.push(named(error));
            return shown;
        }
        let mut entities = laying.room.entities();
        entities.sort_unstable_by_key(|entity| entity.id);
        shown.things = (entities.iter())
            .filter(|e| e.components.model.is_some() || e.components.light.is_some())
            .map(|entity| LaidThing {
                owner,
                id: entity.id,
                at: place_of(&entities, entity),
                model: (entity.components.model.as_ref()).map(|model| model.asset.clone()),
                materials: (entity.components.model.as_ref())
                    .map(|model| model.materials.clone())
                    .unwrap_or_default(),
                light: entity.components.light.clone(),
            })
            .collect();
        // Models with files that are still read come with them.
        const READ: &str = "it is not read yet";
        let straight = |name: &str| {
            let model = self.models.get(name).cloned();
            model.ok_or_else(|| READ.to_owned())
        };
        let picture = |name: &str| {
            let picture = self.pictures.get(name).cloned();
            picture.ok_or_else(|| READ.to_owned())
        };
        let recipes: Vec<_> = laying.laid.recipes.iter().collect();
        let made = side_by_side(&recipes, |(_, recipe)| recipe.make(&straight, &picture));
        for ((name, _), made) in recipes.into_iter().zip(made) {
            match made {
                Ok(model) => {
                    shown.models.insert(name.clone(), Arc::new(model));
                }
                Err(error) if error.ends_with(READ) => {}
                // One such problem is enough for a path.
                Err(error) if shown.problems.is_empty() => shown.problems.push(named(error)),
                Err(_) => {}
            }
        }
        shown
    }
}

impl PathPreview {
    pub fn update(&mut self, scene: &PathScene) -> ShownPaths {
        let relief = match &self.ground {
            Some((ground, relief)) if same(ground.as_ref(), scene.ground.as_ref()) => {
                relief.clone()
            }
            _ => {
                let relief = Arc::new(Relief::new(scene.ground.as_deref()));
                self.ground = Some((scene.ground.clone(), relief.clone()));
                relief
            }
        };
        let mut old = std::mem::take(&mut self.known);
        for path in scene.paths.iter().filter(|path| path.path.lays()) {
            let cause = Cause::of(path, &relief, scene);
            let known = match old.remove(&path.owner) {
                Some(known) if known.cause == cause => known,
                _ => {
                    let shown = cause.make(&relief);
                    Known { cause, shown }
                }
            };
            self.known.insert(path.owner, known);
        }
        let mut all = ShownPaths::default();
        for known in self.known.values() {
            all.things.extend(known.shown.things.iter().cloned());
            let models = known.shown.models.iter();
            all.models
                .extend(models.map(|(name, model)| (name.clone(), model.clone())));
            all.problems.extend(known.shown.problems.iter().cloned());
        }
        all.things.sort_unstable_by_key(|thing| thing.id);
        // Two paths do not know the ids of each other. The running game gives one of them another.
        all.things.dedup_by_key(|thing| thing.id);
        all
    }
}
