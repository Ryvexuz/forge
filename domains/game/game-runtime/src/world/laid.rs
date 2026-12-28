//! What the paths of a level put into it: roads, fences, posts, and the ground below them.
//!
//! All of it becomes part of a copy of the level that the game runs. The ground there has the shape
//! that roads give it, and roads and the things along them are entities like any other, with ids of
//! their own. So they are loaded in parts, collided with, walked on, drawn from afar and sent to
//! other players like everything else. Models of roads and bent ones have no files. The level has
//! them under names that nothing else can have, and they are made when they are needed.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use foundation::quat::{DQuat, Quat};
use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_script::EntityId;
use live_link::curve::{Spot, Way};
use live_link::groundwork::{GroundPath, Groundwork};
use live_link::land::Land;
use live_link::level_document::{
    Asset, AssetKind, Body, Collider, Components, Content, Entity, InRow, LevelDocument, Lies,
    MAX_ALONG_PATH, MAX_AUTHORED_ENTITY_ID, MAX_RESOLVED_ENTITIES, Model as ShownModel, Override,
    Path, PathRow, PrefabInstance, PrefabNode, ResolvedEntity, Shape, Solid, Value, Water,
    entity_in_file,
};
use live_link::relief::Relief;
use scene::gltf::{GlbDocument, GlbMaterial, GlbMesh, GlbNode, GlbPlace, GlbPrimitive};

use super::map::place_of;
use super::models::Model;
use super::project::Files;

mod bend;
mod copies;
mod moved;
mod preview;
mod road;

pub use copies::{copies_have_paths, spawned_as};
pub(super) use moved::MovedPaths;
pub use preview::{LaidThing, PathInLevel, PathPreview, PathScene, ShownPaths};

/// Metres that one piece of a road is long at most, and several bent models that are drawn as one.
const PIECE: f64 = 32.0;
/// The first id for what paths put into a level. Those of the file count from one.
const FIRST_ID: u64 = MAX_AUTHORED_ENTITY_ID.div_ceil(2);

/// Something that has a path, where it is.
#[derive(Debug)]
pub(super) struct Lane {
    owner: EntityId,
    name: String,
    /// What the names of its models begin with.
    models: String,
    path: Path,
    way: Way,
    relief: Arc<Relief>,
}

/// How to make a model that has no file.
#[derive(Clone, Debug)]
enum Recipe {
    /// A piece of a road from one place of a path to another.
    Road { lane: Arc<Lane>, ends: [f64; 2] },
    /// So many copies of a model in a row, bent like the path from `start` on.
    Bent {
        lane: Arc<Lane>,
        row: usize,
        start: f64,
        step: f64,
        count: usize,
    },
}

/// The models that paths need besides those with files.
#[derive(Debug, Default)]
pub struct Laid {
    recipes: BTreeMap<String, Recipe>,
    /// Models that get bent, so that they are read once.
    straight: Mutex<BTreeMap<String, Arc<Model>>>,
    pictures: Mutex<BTreeMap<String, Arc<[u8]>>>,
    /// What the paths of the level put into it, by their entities.
    owned: BTreeMap<EntityId, Owned>,
    /// Prefabs whose roads would lie on the ground of a level, but do not where a script puts them.
    floating: BTreeSet<String>,
}

/// What belongs to one path of the level.
#[derive(Debug)]
struct Owned {
    /// Where the level has the path.
    place: Transform,
    things: Vec<(EntityId, Transform)>,
    /// Something of it has the shape of the ground, or the ground has its shape.
    grounded: bool,
}

/// A level as the game runs it.
pub struct WithPaths {
    pub document: LevelDocument,
    pub entities: Vec<ResolvedEntity>,
    pub laid: Laid,
}

/// Whether something in the level itself has a path.
pub fn has_paths(entities: &[ResolvedEntity]) -> bool {
    entities.iter().any(|e| e.components.path.is_some())
}

/// Puts into a level what its paths say. `entities` are all of its entities in ascending order, and
/// `land` its large ground, if it has that.
pub fn lay(
    document: &LevelDocument,
    entities: &[ResolvedEntity],
    land: Option<Land>,
) -> Result<WithPaths, String> {
    let mut document = document.clone();
    if let Some(terrain) = &mut document.terrain {
        if land.is_some() {
            terrain.land = land;
        }
        let roads = entities.iter().filter_map(|entity| {
            let path = entity.components.path.as_ref()?;
            Some(GroundPath {
                path,
                water: entity.components.water.as_ref(),
                place: place_of(entities, entity),
            })
        });
        if let Some(work) = Groundwork::new(terrain, roads) {
            *terrain = Arc::new(work).lay(terrain);
        }
    }
    let mut with = lay_things(document, entities.to_vec())?;
    copies::lay(&mut with.document, &mut with.laid)?;
    Ok(with)
}

/// Whether the ground has the shape of a path, or of its river, or something of it has that of the
/// ground.
fn is_grounded(entity: &ResolvedEntity, path: &Path) -> bool {
    let water = entity.components.water.as_ref();
    path.is_grounded() || water.is_some_and(Water::digs)
}

/// As [`lay`] for a level whose ground has the roads in it already.
pub fn lay_things(
    document: LevelDocument,
    entities: Vec<ResolvedEntity>,
) -> Result<WithPaths, String> {
    let paths: Vec<(&ResolvedEntity, &Path)> = (entities.iter())
        .filter_map(|entity| Some((entity, entity.components.path.as_ref()?)))
        .filter(|(entity, path)| path.lays() || is_grounded(entity, path))
        .collect();
    let relief = Arc::new(Relief::new(document.terrain.as_ref()));
    let lanes = paths.into_iter().map(|(entity, path)| Lane {
        owner: entity.id,
        name: entity.name.clone(),
        models: format!("{} {}", entity.name, entity.id),
        way: Way::new(path, place_of(&entities, entity)),
        path: path.clone(),
        relief: relief.clone(),
    });
    let lanes: Vec<Arc<Lane>> = lanes.map(Arc::new).collect();
    let mut laid = Laid::default();
    for lane in &lanes {
        let owner = entities.iter().find(|entity| entity.id == lane.owner);
        let owned = Owned {
            place: owner.map_or(Transform::IDENTITY, |entity| place_of(&entities, entity)),
            things: Vec::new(),
            grounded: owner.is_some_and(|entity| is_grounded(entity, &lane.path)),
        };
        laid.owned.insert(lane.owner, owned);
    }
    let mut out = Laying {
        room: Room::Level {
            used: document.entities.keys().copied().collect(),
            entities,
        },
        document,
        laid,
    };
    for lane in &lanes {
        out.lane(lane)
            .map_err(|error| format!("the path of \"{}\" ({}): {error}", lane.name, lane.owner))?;
    }
    let mut entities = out.room.entities();
    entities.sort_unstable_by_key(|entity| entity.id);
    Ok(WithPaths {
        document: out.document,
        entities,
        laid: out.laid,
    })
}

struct Laying {
    document: LevelDocument,
    laid: Laid,
    room: Room,
}

/// Where the things of a path go.
enum Room {
    Level {
        entities: Vec<ResolvedEntity>,
        used: BTreeSet<u64>,
    },
    /// Into a prefab, below the node with the path.
    Copy { nodes: BTreeMap<u32, PrefabNode> },
}

impl Room {
    /// What is in the level now, in no order.
    fn entities(self) -> Vec<ResolvedEntity> {
        match self {
            Self::Level { entities, .. } => entities,
            Self::Copy { .. } => Vec::new(),
        }
    }
}

impl Laying {
    fn lane(&mut self, lane: &Arc<Lane>) -> Result<(), String> {
        let mut count = 0;
        let road = lane.path.road.as_ref();
        if road.is_some_and(|road| road.surface.is_some()) {
            let length = lane.way.length();
            let pieces = (length / PIECE).ceil().max(1.0) as usize;
            let end = |index: usize| length * index as f64 / pieces as f64;
            for index in 0..pieces {
                let recipe = Recipe::Road {
                    lane: lane.clone(),
                    ends: [end(index), end(index + 1)],
                };
                let friction = road.and_then(|road| road.surface.as_ref());
                let friction = friction.map_or(0.5, |surface| surface.friction);
                self.made(lane, 0, index, recipe, Some(friction))?;
            }
            count += pieces;
        }
        for (index, row) in lane.path.rows.iter().enumerate() {
            let steps = Steps::of(row, &lane.way);
            count += steps.count;
            if count > MAX_ALONG_PATH {
                return Err(format!(
                    "it puts {count} things into the level, at most {MAX_ALONG_PATH} are allowed"
                ));
            }
            self.row(lane, index, row, &steps)?;
        }
        Ok(())
    }

    fn row(
        &mut self,
        lane: &Arc<Lane>,
        index: usize,
        row: &PathRow,
        steps: &Steps,
    ) -> Result<(), String> {
        if row.bend {
            let together = ((PIECE / steps.step) as usize).max(1);
            for (n, first) in (0..steps.count).step_by(together).enumerate() {
                let recipe = Recipe::Bent {
                    lane: lane.clone(),
                    row: index,
                    start: steps.start + first as f64 * steps.step,
                    step: steps.step,
                    count: together.min(steps.count - first),
                };
                let friction = (row.solid != Solid::Not).then_some(0.5);
                self.made(lane, index + 1, n, recipe, friction)?;
            }
            return Ok(());
        }
        for n in 0..steps.count {
            let spot = lane.way.spot(steps.start + n as f64 * steps.step);
            let transform = lane.stand(row, &spot)?;
            let content = match &row.what {
                InRow::Model(asset) => {
                    let solid = (row.solid != Solid::Not)
                        .then(|| Collider::new(Shape::Mesh(asset.clone()), Body::Static));
                    lane.own(index + 1, asset.clone(), solid)
                }
                InRow::Prefab(prefab) => {
                    let root = self.document.prefabs.get(prefab).and_then(|p| p.root());
                    let known = Override {
                        set: Components {
                            properties: lane.properties(),
                            ..Components::default()
                        },
                        ..Override::default()
                    };
                    Content::Instance(PrefabInstance {
                        prefab: prefab.clone(),
                        overrides: root.into_iter().map(|root| (root, known.clone())).collect(),
                    })
                }
            };
            self.add(lane, index + 1, n, transform, content)?;
        }
        Ok(())
    }

    /// Adds something whose model has to be made.
    fn made(
        &mut self,
        lane: &Arc<Lane>,
        kind: usize,
        n: usize,
        recipe: Recipe,
        friction: Option<f32>,
    ) -> Result<(), String> {
        let name = format!("({} {kind} {n})", lane.models);
        let asset = Asset {
            kind: AssetKind::Model,
            path: String::new(),
            sha256: String::new(),
            bytes: 0,
        };
        self.document.assets.insert(name.clone(), asset);
        let transform = Transform {
            translation: recipe.middle().into(),
            ..Transform::IDENTITY
        };
        let solid = friction.map(|friction| Collider {
            friction,
            ..Collider::new(Shape::Mesh(name.clone()), Body::Static)
        });
        self.laid.recipes.insert(name.clone(), recipe);
        self.add(lane, kind, n, transform, lane.own(kind, name, solid))
    }

    fn add(
        &mut self,
        lane: &Lane,
        kind: usize,
        n: usize,
        transform: Transform,
        content: Content,
    ) -> Result<(), String> {
        let name = match kind {
            0 => format!("{} road", lane.name),
            _ => format!("{} {}", lane.name, n + 1),
        };
        let (entities, used) = match &mut self.room {
            Room::Copy { nodes } => {
                return copies::add(&self.document, nodes, lane, name, transform, content);
            }
            Room::Level { entities, used } => (entities, used),
        };
        // Independent of everything else in the level, so that a saved game finds it again when
        // somebody has changed another path.
        let mut id = FIRST_ID | (mixed(lane.owner, kind, n) & (FIRST_ID - 1));
        while !used.insert(id) {
            id = FIRST_ID | ((id + 1) & (FIRST_ID - 1));
        }
        let all = &self.document.entities;
        let first = entity_in_file(lane.owner).unwrap_or(lane.owner);
        let above = |entity: &&Entity| all.get(&entity.parent?);
        let owner = std::iter::successors(all.get(&first), above).last();
        let entity = Entity {
            name,
            parent: None,
            transform,
            always: owner.is_some_and(|owner| owner.always),
            layer: owner.and_then(|owner| owner.layer.clone()),
            content,
        };
        self.document.entities.insert(id, entity);
        let added = self.document.resolve_one(id).map_err(|e| e.to_string())?;
        entities.extend(added);
        if let Some(owned) = self.laid.owned.get_mut(&lane.owner) {
            owned.things.push((id, transform));
        }
        if entities.len() > MAX_RESOLVED_ENTITIES {
            return Err(format!(
                "with what stands along it, the level has more than {MAX_RESOLVED_ENTITIES} \
                 entities"
            ));
        }
        Ok(())
    }
}

/// Spreads out numbers that are near each other.
fn mixed(owner: EntityId, kind: usize, n: usize) -> u64 {
    [owner, kind as u64, n as u64]
        .into_iter()
        .fold(0, |hash, value| {
            let mut x = (hash ^ value).wrapping_add(0x9E37_79B9_7F4A_7C15);
            x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            x ^ (x >> 31)
        })
}

/// Where the things of a row are.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Steps {
    start: f64,
    step: f64,
    count: usize,
}

impl Steps {
    fn of(row: &PathRow, way: &Way) -> Self {
        let [start, end] = row.gaps.map(f64::from);
        let length = way.length() - start - end;
        let mut step = f64::from(row.every);
        if length < 0.0 {
            return Self {
                start,
                step,
                count: 0,
            };
        }
        let mut steps = (length / step + 1e-6).floor();
        if row.fit {
            steps = (length / step).round().max(1.0);
            step = (length / steps).max(1e-3);
        }
        // Bent ones fill the way from step to step. Others stand at its ends too, unless that is
        // the same place.
        let whole = way.is_closed() && start + end == 0.0 && steps * step > length - step * 0.5;
        let more = u8::from(!row.bend && !whole);
        Self {
            start,
            step,
            count: steps as usize + usize::from(more),
        }
    }
}

/// The turn whose axes are these, X, Y and Z.
fn turn_of(x: DVec3, y: DVec3, z: DVec3) -> DQuat {
    DQuat::from_mat3(foundation::mat::DMat3::from_cols(x, y, z)).normalize()
}

impl Lane {
    /// Everything that is laid knows by whom.
    fn properties(&self) -> BTreeMap<String, Value> {
        [("path".to_owned(), Value::Entity(self.owner))].into()
    }

    /// What it lays as an entity: `kind` 0 for the road, or else one more than the index of the row.
    fn own(&self, kind: usize, asset: String, collider: Option<Collider>) -> Content {
        let mut model = ShownModel::new(asset);
        let material = match kind.checked_sub(1) {
            None => {
                (self.path.road.as_ref()).and_then(|road| road.surface.as_ref()?.material.as_ref())
            }
            Some(row) => self.path.rows[row].material.as_ref(),
        };
        let worn = material.map(|material| (String::new(), material.clone()));
        model.materials.extend(worn);
        Content::Own(Box::new(Components {
            model: Some(model),
            collider,
            properties: self.properties(),
            ..Components::default()
        }))
    }

    /// Where a thing of a row stands at a place of the path.
    fn stand(&self, row: &PathRow, spot: &Spot) -> Result<Transform, String> {
        let mut at = spot.at + spot.right * f64::from(row.side);
        let up = if row.ground {
            at.y = self.relief.height(at.x, at.z)?;
            self.relief.up(at.x, at.z)?
        } else {
            spot.up()
        };
        let up = if row.upright { DVec3::Y } else { up };
        // As near to the way of the path as the axis up allows.
        let right = spot.forward.cross(up).try_normalize(1e-6);
        let right = right.unwrap_or(spot.right);
        let turn = turn_of(right, up, right.cross(up));
        let own = DQuat::from_axis_angle(DVec3::Y, f64::from(row.turn).to_radians());
        let turn = (turn * own).normalize();
        let size = row.size;
        Ok(Transform {
            translation: (at + up * f64::from(row.up)).into(),
            rotation: Quat::new(turn.w as f32, turn.x as f32, turn.y as f32, turn.z as f32),
            scale: Vec3::splat(size),
        })
    }
}

/// Finds a picture by its asset name.
type Pictures<'a> = dyn Fn(&str) -> Result<Arc<[u8]>, String> + 'a;

impl Recipe {
    fn lane(&self) -> &Arc<Lane> {
        match self {
            Self::Road { lane, .. } | Self::Bent { lane, .. } => lane,
        }
    }

    fn ends(&self) -> [f64; 2] {
        match self {
            Self::Road { ends, .. } => *ends,
            Self::Bent {
                start, step, count, ..
            } => [*start, *start + *step * *count as f64],
        }
    }

    /// Where the origin of the model is.
    fn middle(&self) -> DVec3 {
        let [from, to] = self.ends();
        let mut at = self.lane().way.spot((from + to) * 0.5).at;
        if self.on_ground() {
            at.y = self.lane().relief.height(at.x, at.z).unwrap_or(at.y);
        }
        at
    }

    /// Makes the model from others with a file and from pictures, which are asked for by their asset
    /// names.
    fn make(
        &self,
        straight: &dyn Fn(&str) -> Result<Arc<Model>, String>,
        picture: &Pictures<'_>,
    ) -> Result<Model, String> {
        let made = match self {
            Self::Road { lane, ends } => road::piece(lane, *ends, self.middle(), picture)?,
            Self::Bent {
                lane,
                row,
                start,
                step,
                count,
            } => {
                let row = &lane.path.rows[*row];
                let InRow::Model(asset) = &row.what else {
                    return Err("only a model can bend".to_owned());
                };
                let bent = bend::Bent {
                    lane,
                    row,
                    start: *start,
                    step: *step,
                    count: *count,
                };
                let straight = straight(asset)?;
                let made = bent.of(&straight.document, self.middle())?;
                if row.solid == Solid::Box {
                    let block = bent.block(&straight.document, self.middle())?;
                    return Model::with_solid(made, block);
                }
                made
            }
        };
        Model::of(made)
    }

    fn on_ground(&self) -> bool {
        let path = &self.lane().path;
        match self {
            Self::Road { .. } => {
                (path.road.as_ref()).is_some_and(|road| matches!(road.lies, Lies::Follow))
            }
            Self::Bent { row, .. } => path.rows[*row].ground,
        }
    }

    /// Metres that the model reaches from its origin at most, sideways and along. `size` knows that
    /// of models with a file.
    fn reach(&self, size: impl Fn(&str) -> f32) -> f32 {
        let [from, to] = self.ends();
        let path = &self.lane().path;
        let beside = match self {
            Self::Road { .. } => {
                let widths = path.points.iter().filter_map(|point| point.width);
                // A sharp corner sticks out.
                widths.fold(path.width, f32::max) * 1.5
            }
            Self::Bent { row, .. } => {
                let row = &path.rows[*row];
                let own = match &row.what {
                    InRow::Model(asset) => size(asset) * row.size,
                    InRow::Prefab(_) => 0.0,
                };
                own + row.side.abs() + row.up.abs()
            }
        };
        ((to - from) * 0.5) as f32 + beside
    }
}

/// Hands out what is known by a name, or else finds it out.
fn once<T: ?Sized>(
    known: &Mutex<BTreeMap<String, Arc<T>>>,
    name: &str,
    make: impl FnOnce() -> Result<Arc<T>, String>,
) -> Result<Arc<T>, String> {
    let known = || known.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(found) = known().get(name) {
        return Ok(found.clone());
    }
    let made = make()?;
    Ok(known().entry(name.to_owned()).or_insert(made).clone())
}

impl Laid {
    /// The models that have to be made.
    pub fn names(&self) -> impl Iterator<Item = &String> {
        self.recipes.keys()
    }

    /// How far a model reaches from its origin. `size` knows that of models with a file.
    pub fn reach(&self, name: &str, size: impl Fn(&str) -> f32) -> f32 {
        match self.recipes.get(name) {
            Some(recipe) => recipe.reach(size),
            None => size(name),
        }
    }

    /// Models that have been read already need not be read again to bend them.
    pub fn know(&self, models: &BTreeMap<String, Arc<Model>>) {
        let bent = self.recipes.values().filter_map(|recipe| match recipe {
            Recipe::Bent { lane, row, .. } => match &lane.path.rows[*row].what {
                InRow::Model(asset) => Some(asset),
                InRow::Prefab(_) => None,
            },
            Recipe::Road { .. } => None,
        });
        let known = bent.filter_map(|name| Some((name.clone(), models.get(name)?.clone())));
        let mut straight = self.straight.lock().unwrap_or_else(PoisonError::into_inner);
        straight.extend(known);
    }

    /// Makes a model of a path, or reads any other one of the level.
    pub fn model(
        &self,
        files: &Files,
        document: &LevelDocument,
        name: &str,
    ) -> Result<Model, String> {
        let Some(recipe) = self.recipes.get(name) else {
            return files.model(document, name);
        };
        let picture = |name: &str| {
            once(&self.pictures, name, || {
                files.bytes(document, name).map(Into::into)
            })
        };
        let straight = |name: &str| {
            let read = once(&self.straight, name, || {
                files.model(document, name).map(Arc::new)
            });
            read.map_err(|e| format!("model `{name}`: {e}"))
        };
        recipe.make(&straight, &picture)
    }
}

fn empty() -> GlbDocument {
    GlbDocument {
        meshes: Vec::new(),
        nodes: Vec::new(),
        materials: Vec::new(),
        textures: Vec::new(),
        samplers: Vec::new(),
        images: Vec::new(),
        skins: Vec::new(),
        animations: Vec::new(),
        shown: Vec::new(),
        vrm: None,
    }
}

/// What the pieces of one road or one row have in common, for models that no file has.
pub(super) fn whole_of(model: &str) -> Option<&str> {
    let (whole, piece) = model
        .strip_prefix('(')?
        .strip_suffix(')')?
        .rsplit_once(' ')?;
    piece.parse::<usize>().ok().map(|_| whole)
}

/// Whether it is a piece of a road, which has coordinates in metres.
pub(super) fn is_road(model: &str) -> bool {
    whole_of(model).is_some_and(|whole| whole.ends_with(" 0"))
}

/// A model of one mesh that stands at its origin.
fn one_mesh(primitives: Vec<GlbPrimitive>, materials: Vec<GlbMaterial>) -> GlbDocument {
    let still: [[f64; 4]; 4] =
        std::array::from_fn(|r| std::array::from_fn(|c| f64::from(u8::from(r == c))));
    GlbDocument {
        meshes: vec![GlbMesh {
            name: None,
            primitives,
            morph_weights: Vec::new(),
        }],
        nodes: vec![GlbNode {
            name: None,
            parent: None,
            mesh: Some(0),
            skin: None,
            morph_weights: None,
            place: GlbPlace {
                translation: [0.0; 3],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0; 3],
            },
            local_matrix: still,
            world_matrix: still,
        }],
        shown: vec![true],
        materials,
        ..empty()
    }
}

fn no_points(material: Option<usize>) -> GlbPrimitive {
    GlbPrimitive {
        positions: Vec::new(),
        normals: Vec::new(),
        texcoords: Vec::new(),
        texcoords_1: Vec::new(),
        colors: Vec::new(),
        tangents: Vec::new(),
        joints: Vec::new(),
        weights: Vec::new(),
        indices: Vec::new(),
        material,
        morph_targets: Vec::new(),
    }
}
