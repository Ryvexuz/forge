//! Walkers: the surfaces of a level, and who walks where on them.
//!
//! The surfaces are built from the terrain and from the colliders that are static, or kinematic
//! and at rest; everything else that is solid is walked around. A level without parts is built as
//! a whole when it is entered. A level in parts has surfaces where something is loaded, built a
//! few tiles per step. Large ground is there where physics has it. A
//! [smooth](super::GameOptions::smooth) game builds beside the step and takes what is done;
//! otherwise the game waits, so that the same input gives the same game.

mod ground;
mod preview;
mod route;
mod tiles;
mod water;
mod wide;

pub use preview::NavPreview;
pub use tiles::Tiles;
pub(super) use tiles::of_all_levels;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use foundation::hash::Fnv1a64Hasher;
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_physics::Mesh;
use game_script::{
    EntityId, GameHost, GraphValue, NavHost, NavPath, ScriptRuntime, WalkEvent, WalkOptions,
    WalkTarget, Walking,
};
use live_link::level_document::{
    Body, Collider, LevelDocument, NAV_GROUND, NavSize, Shape, WorldSettings,
};
use navigation::{
    AgentParams, AgentShape, BuildSettings, BuiltTile, Crowd, CrowdSettings, Filter, Geometry,
    Link, NavMesh, Path, PathError, PathQuery, Sorted, Sorter, Status, Volume,
};

use self::ground::Bounds;
use self::route::{Aim, Routes};
use self::wide::{Wide, Work};
use super::crew::Task;
use super::entities::Entity;
use super::ground::Ground;
use super::map::{Area, Cell, cell_of};
use super::plants::{self, Grove};
use super::solid::lots;
use super::state::{STEP, TERRAIN_ENTITY, World};
use threads::Pool;

/// The polygons that the ways scripts wait for may look at in one step, all together.
const ASKED_PER_STEP: usize = 2048;
/// More ways than this are not waited for at once, and no more are kept to be fetched.
const MOST_ASKED: usize = 1024;
/// A goal that moves less than this from one time to the next is the same walk, in metres.
const A_LITTLE_WAY: f32 = 1.0;

/// Tiles of each size built per step for what changes while the game runs, where the game waits
/// for them.
const TILES_PER_STEP: usize = 8;
/// The same where they are built beside it, on all threads. Walkers that are fast on large ground
/// stop at its edge with fewer.
const TILES_BESIDE: usize = 32;
/// Tiles of each size that a step builds itself, on all threads, where play has just changed the
/// ground: whoever walks there uses the hole in a wall in the next step. One thing touches four
/// at most, where tiles meet, and what is left is built beside the game.
const TILES_AT_ONCE: usize = 4;
/// Pieces of large ground that go into the surfaces of a played game per step.
const PIECES_PER_STEP: usize = 2;
/// How far beside the straight way a walker expects a way that it cannot see yet, in metres.
const AROUND_WAY: f32 = 48.0;
/// How exactly a walker sees where large ground ends, in metres. Its own ground comes from further
/// away than this.
const GROUND_STEP: f32 = 4.0;
/// Steps that something kinematic has to stand still before it counts as ground.
const REST_STEPS: u32 = 10;
/// Steps between two looks at where the ground has to be.
const LOOK_EVERY: u32 = 15;
/// How fast walkers turn to where they go, in radians per second.
const TURN: f32 = 3.0 * std::f32::consts::PI;
/// This close to a point counts as there, unless a script says otherwise.
const ARRIVE: f32 = 0.15;
/// Sources of terrain squares, above every entity id.
const SQUARES: u64 = 1 << 62;
/// Added to those for what stands on such a square.
const POSTS: u64 = 1 << 63;

/// Where a walker was sent. It stays with the entity while its part of the world sleeps and in
/// saved games.
#[derive(Clone, Debug, PartialEq)]
pub struct WalkGoal {
    pub to: GoalTo,
    pub options: WalkOptions,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GoalTo {
    Target(WalkTarget),
    /// Stay this close to another entity.
    Follow(EntityId, f32),
}

/// The surfaces of a level for a picture of them in an editor.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NavDrawing {
    /// Polygons as triangles, with their area type.
    pub triangles: Vec<([Vec3; 3], u8)>,
    /// Start and end of every link, and whether it is in use.
    pub links: Vec<(Vec3, Vec3, bool)>,
    /// The way of every walker that is under way.
    pub paths: Vec<(EntityId, Vec<Vec3>)>,
}

/// A change to what the surfaces are built from.
#[derive(Debug)]
enum Change {
    Source(u64, Option<Arc<Geometry>>),
    Volume(u64, Option<Volume>),
    Link(u64, Option<Link>),
}

type Batch = Vec<(usize, Vec<BuiltTile>)>;

/// Ground that is ready to go into the surfaces, sorted for each of them.
type Laid = Vec<Sorted>;

fn sort(sorters: &[Sorter], geometry: Geometry) -> Result<Laid, String> {
    let geometry = Arc::new(geometry);
    let all = sorters.iter().map(|sorter| sorter.sort(geometry.clone()));
    all.collect::<Result<_, _>>()
        .map_err(|e| format!("navigation of the ground: {e}"))
}

#[derive(Default)]
enum Surfaces {
    /// The level has no navigation.
    #[default]
    None,
    /// The level is being put together.
    Collecting(Vec<Change>),
    /// Built beside the game, with what changes meanwhile and whether that comes of play.
    Building(Task<Result<Vec<NavMesh>, String>>, Vec<(Change, bool)>),
    Ready(Vec<NavMesh>, Option<Task<Batch>>),
}

/// Something that is not a walker but matters to them.
#[derive(Debug)]
struct Thing {
    collider: Option<Collider>,
    /// Where it was last seen.
    pose: Transform,
    /// Whether it is part of the surfaces now.
    ground: bool,
    /// Steps since it last moved.
    still: u32,
    link: bool,
    volume: bool,
}

impl Thing {
    fn kinematic(&self) -> bool {
        matches!(&self.collider, Some(c) if c.body == Body::Kinematic)
    }

    /// Whether walkers walk around it rather than on it.
    fn in_the_way(&self) -> bool {
        match &self.collider {
            Some(collider) => match collider.body {
                Body::Character { .. } => true,
                // What fell apart is ground where its parts lie.
                Body::Dynamic { .. } | Body::Kinematic => !self.ground,
                Body::Static | Body::Sensor => false,
            },
            None => false,
        }
    }
}

#[derive(Debug)]
struct Ride {
    from: Vec3,
    to: Vec3,
    /// How far along, from 0 to 1.
    done: f32,
    seconds: f32,
    /// The script takes it across.
    scripted: bool,
}

#[derive(Debug)]
struct Walker {
    collider: Collider,
    scale: Vec3,
    bounds: Bounds,
    goal: Option<WalkGoal>,
    state: Walking,
    /// Whether the crowd knows it.
    agent: bool,
    params: Option<AgentParams>,
    /// The point the crowd was last sent to for this goal.
    sent: Option<Vec3>,
    /// Sent with others to places around a point.
    group: bool,
    /// Whether the walk decides how it moves.
    driving: bool,
    /// The rotation the walk gave it last.
    faced: Option<Quat>,
    /// A script turned it since, so it faces where the script says.
    turned: bool,
    ride: Option<Ride>,
    /// Sent to a place on the way, because the rest of it is not loaded.
    partial: bool,
    speed_given: f32,
}

/// Ways that scripts asked for without waiting.
#[derive(Default)]
struct Asked {
    /// Looked for one after the other: the number to fetch it with, its navigation size.
    waiting: VecDeque<(u64, usize, PathQuery)>,
    found: BTreeMap<u64, NavPath>,
    /// The number given out last.
    tickets: u64,
}

impl Asked {
    fn answer(&mut self, ticket: u64, path: NavPath) {
        self.found.insert(ticket, path);
        // Whoever asked for the oldest is not coming back for it.
        while self.found.len() > MOST_ASKED {
            self.found.pop_first();
        }
    }

    fn look(&mut self, meshes: &[NavMesh]) {
        let mut left = ASKED_PER_STEP;
        while left > 0 {
            let Some((ticket, size, query)) = self.waiting.front_mut() else {
                break;
            };
            let ticket = *ticket;
            let (used, found) = match meshes.get(*size) {
                Some(mesh) => mesh.advance_path(query, left),
                None => (1, Some(Err(PathError::StartOffMesh))),
            };
            left = left.saturating_sub(used.max(1));
            if let Some(found) = found {
                self.waiting.pop_front();
                self.answer(ticket, nav_path(found));
            }
        }
    }
}

/// A way as scripts get it. Without ground at an end there is none.
fn nav_path(found: Result<Path, PathError>) -> NavPath {
    match found {
        Ok(path) => NavPath {
            points: path.points.iter().map(|point| point.position).collect(),
            complete: path.complete,
        },
        Err(_) => NavPath::default(),
    }
}

/// Whether a new goal is the old one again, or a place that is a little way off it.
fn goes_on(old: GoalTo, new: GoalTo) -> bool {
    match (old, new) {
        (GoalTo::Target(WalkTarget::Point(old)), GoalTo::Target(WalkTarget::Point(new))) => {
            old.distance(new) < A_LITTLE_WAY
        }
        (GoalTo::Target(WalkTarget::Entity(old)), GoalTo::Target(WalkTarget::Entity(new)))
        | (GoalTo::Follow(old, _), GoalTo::Follow(new, _)) => old == new,
        _ => false,
    }
}

/// The walking of one level.
#[derive(Default)]
pub(super) struct Walk {
    surfaces: Surfaces,
    sizes: Vec<NavSize>,
    areas: BTreeMap<String, u8>,
    filter: Filter,
    crowd: Option<Crowd>,
    walkers: BTreeMap<EntityId, Walker>,
    things: BTreeMap<EntityId, Thing>,
    /// Those of `things` that can stand in the way: whatever is not static.
    loose: BTreeSet<EntityId>,
    /// Kinematic things that moved and have not rested long enough.
    settling: BTreeSet<EntityId>,
    flooded: water::Flooded,
    /// What came apart, with its parts that are in the surfaces. `None` where that has just
    /// happened and the surfaces do not know yet.
    broken: BTreeMap<EntityId, Option<Vec<(u64, usize)>>>,
    /// Side of a part of the level, for one that is loaded in parts.
    cell: Option<f32>,
    /// The parts whose terrain is in the surfaces.
    squares: BTreeSet<Cell>,
    /// The terrain of a level in parts, and the square of it that is being cut beside the game.
    terrain: Option<Arc<Ground>>,
    cutting: Option<(Cell, Task<Result<Laid, String>>)>,
    wide: Option<Wide>,
    /// Long ways over large ground.
    routes: Option<Routes>,
    events: Vec<(EntityId, WalkEvent)>,
    asked: Asked,
    steps: u32,
    /// Where built tiles are kept from one start to the next. It stays from level to level.
    kept: Option<Arc<Tiles>>,
}

impl std::fmt::Debug for Walk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Walk({} walkers)", self.walkers.len())
    }
}

fn shape_of(size: &NavSize) -> AgentShape {
    AgentShape {
        radius: size.radius,
        height: size.height,
        max_climb: size.climb,
        max_slope: size.slope.to_radians(),
    }
}

fn settings_of(size: &NavSize, pool: Pool) -> BuildSettings {
    BuildSettings {
        cell_size: size.cell_size(),
        pool,
        ..BuildSettings::default()
    }
}

fn meshes(sizes: &[NavSize], pool: &Pool) -> Result<Vec<NavMesh>, String> {
    sizes
        .iter()
        .map(|size| {
            NavMesh::new(shape_of(size), settings_of(size, pool.clone()))
                .map_err(|e| format!("navigation: {e}"))
        })
        .collect()
}

fn keep_in(meshes: &mut [NavMesh], kept: Option<&Arc<Tiles>>) {
    let Some(kept) = kept else {
        return;
    };
    for mesh in meshes {
        mesh.keep_in(kept.clone());
    }
}

/// The number of each area type of a level, and what crossing it costs.
fn areas_of(world: &WorldSettings) -> (BTreeMap<String, u8>, Filter) {
    let mut areas = BTreeMap::from([(NAV_GROUND.to_owned(), navigation::GROUND)]);
    let mut filter = Filter::default();
    for (next, (name, &cost)) in world.nav_areas.iter().enumerate() {
        let area = match name == NAV_GROUND {
            true => navigation::GROUND,
            // Checked levels have fewer areas than there are numbers.
            false => u8::try_from(next + 1).unwrap_or(navigation::GROUND),
        };
        areas.insert(name.clone(), area);
        filter.set_cost(area, cost);
    }
    (areas, filter)
}

/// Returns what could not be taken.
fn apply(meshes: &mut [NavMesh], change: &Change) -> Result<(), String> {
    for mesh in meshes {
        let done = match change {
            Change::Source(id, Some(geometry)) => mesh.set_source(*id, geometry.clone()),
            Change::Source(id, None) => {
                mesh.remove_source(*id);
                Ok(())
            }
            Change::Volume(id, Some(volume)) => mesh.set_volume(*id, volume.clone()),
            Change::Volume(id, None) => {
                mesh.remove_volume(*id);
                Ok(())
            }
            Change::Link(id, Some(link)) => mesh.set_link(*id, *link),
            Change::Link(id, None) => {
                mesh.remove_link(*id);
                Ok(())
            }
        };
        let id = match change {
            Change::Source(id, _) | Change::Volume(id, _) | Change::Link(id, _) => id,
        };
        done.map_err(|e| format!("navigation of entity {id}: {e}"))?;
    }
    Ok(())
}

/// [`apply`] in a game. What comes of play, such as where something has been pushed, has no end
/// of places it could be: tiles with that are looked up but not kept.
fn apply_in_game(meshes: &mut [NavMesh], change: &Change, of_play: bool) -> Result<(), String> {
    meshes
        .iter_mut()
        .for_each(|mesh| mesh.keep_changes(!of_play));
    let done = apply(meshes, change);
    meshes.iter_mut().for_each(|mesh| mesh.keep_changes(true));
    done
}

/// The whole of a level at once.
fn whole(
    sizes: &[NavSize],
    pool: Pool,
    changes: Vec<Change>,
    terrain: Option<Ground>,
    kept: Option<&Arc<Tiles>>,
    filter: &Filter,
) -> Result<Vec<NavMesh>, String> {
    let mut meshes = meshes(sizes, &pool)?;
    keep_in(&mut meshes, kept);
    if let Some(terrain) = terrain {
        let geometry = Arc::new(ground::terrain(&terrain, None));
        apply(&mut meshes, &Change::Source(TERRAIN_ENTITY, Some(geometry)))?;
    }
    for change in &changes {
        apply(&mut meshes, change)?;
    }
    for mesh in &mut meshes {
        mesh.rebuild();
        // Or the first step would, when the first walker asks for a place to go.
        mesh.connect(filter);
    }
    Ok(meshes)
}

fn square_source(square: Cell) -> u64 {
    let part = |n: i32| u64::from(n as u32) & 0x7fff_ffff;
    SQUARES | part(square[0]) << 31 | part(square[1])
}

/// What stands in the way in a square of the ground.
fn planted(square: Cell, area: &plants::Area, grove: &Grove) -> Result<Change, String> {
    let posts = grove.posts(area)?;
    let geometry = (!posts.is_empty()).then(|| Arc::new(ground::posts(&posts)));
    Ok(Change::Source(square_source(square) | POSTS, geometry))
}

/// The angle around the vertical that a direction points to, from -Z.
fn heading(direction: Vec3) -> f32 {
    (-direction.x).atan2(-direction.z)
}

fn across(a: Vec3, b: Vec3) -> f32 {
    (a.x - b.x).hypot(a.z - b.z)
}

impl Walk {
    pub fn new(document: &LevelDocument, pool: Pool, kept: Option<Arc<Tiles>>) -> Self {
        let sizes = document.world.navigation.clone();
        if sizes.is_empty() {
            return Self {
                kept,
                ..Self::default()
            };
        }
        let (areas, filter) = areas_of(&document.world);
        Self {
            surfaces: Surfaces::Collecting(Vec::new()),
            sizes,
            areas,
            filter,
            crowd: Some(Crowd::new(CrowdSettings {
                pool,
                ..CrowdSettings::default()
            })),
            cell: document.world.parts.map(|parts| parts.cell),
            kept,
            ..Self::default()
        }
    }

    fn off(&self) -> bool {
        matches!(self.surfaces, Surfaces::None)
    }

    fn change(&mut self, change: Change, of_play: bool) -> Result<(), String> {
        self.map_changed(&change);
        match &mut self.surfaces {
            Surfaces::None => Ok(()),
            Surfaces::Collecting(later) => {
                later.push(change);
                Ok(())
            }
            Surfaces::Building(_, later) => {
                later.push((change, of_play));
                Ok(())
            }
            Surfaces::Ready(meshes, _) => apply_in_game(meshes, &change, of_play),
        }
    }

    /// Forgets what the map of long ways knows of where a change is.
    fn map_changed(&mut self, change: &Change) {
        let Some(routes) = &mut self.routes else {
            return;
        };
        let around = |points: &mut dyn Iterator<Item = Vec3>| {
            let first = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
            let (low, high) = points.fold(first, |(low, high), at| (low.min(at), high.max(at)));
            (low.x <= high.x).then_some((low, high))
        };
        match change {
            // The ground itself and what grows on it the map reads for itself.
            Change::Source(id, _) if id & (SQUARES | POSTS) != 0 => {}
            Change::Source(id, geometry) => {
                let points = geometry.as_ref().map(|geometry| &geometry.vertices);
                let bounds = points.and_then(|points| around(&mut points.iter().copied()));
                routes.changed(*id, bounds);
            }
            Change::Volume(id, volume) => {
                let bounds = volume.as_ref().and_then(|volume| {
                    around(&mut volume.outline.iter().map(|&[x, z]| Vec3::new(x, 0.0, z)))
                });
                routes.changed(*id, bounds);
            }
            Change::Link(id, link) => routes.linked(*id, *link),
        }
    }

    fn meshes(&self) -> &[NavMesh] {
        match &self.surfaces {
            Surfaces::Ready(meshes, _) => meshes,
            _ => &[],
        }
    }

    /// Whether tiles are still to come around the way of a walker, so that there may be one that
    /// cannot be seen yet. Elsewhere in a large level there are always some.
    fn pending(&self, walker: &Walker, feet: Vec3) -> bool {
        let Surfaces::Ready(meshes, _) = &self.surfaces else {
            return !self.off();
        };
        let mesh = meshes.get(walker.params.as_ref().map_or(0, |params| params.surface));
        let to = walker.sent.unwrap_or(feet);
        let around = Vec3::splat(AROUND_WAY);
        mesh.is_some_and(|mesh| mesh.waits_between(feet.min(to) - around, feet.max(to) + around))
    }

    fn sorters(&self) -> Vec<Sorter> {
        self.meshes().iter().map(NavMesh::sorter).collect()
    }

    fn size_index(&self, name: Option<&str>) -> Result<usize, String> {
        match name {
            None => Ok(0),
            Some(name) => self
                .sizes
                .iter()
                .position(|size| size.name.as_deref() == Some(name))
                .ok_or_else(|| format!("there is no navigation size `{name}`")),
        }
    }

    fn is_loaded(&self, at: Vec3) -> bool {
        self.cell
            .is_none_or(|size| self.squares.contains(&cell_of(at, size)))
            && self.wide.as_ref().is_none_or(|wide| wide.holds(at))
    }

    /// The goal of a walker, to keep it while the walker sleeps.
    pub fn goal(&self, id: EntityId) -> Option<WalkGoal> {
        self.walkers.get(&id)?.goal.clone()
    }

    pub fn hash(&self, hash: &mut Fnv1a64Hasher) {
        for (id, walker) in &self.walkers {
            hash.update(&id.to_le_bytes());
            hash.update(&[walker.state as u8]);
        }
    }

    fn set_state(&mut self, id: EntityId, state: Walking) {
        let Some(walker) = self.walkers.get_mut(&id) else {
            return;
        };
        if walker.state == state {
            return;
        }
        walker.state = state;
        match state {
            Walking::Arrived => self.events.push((id, WalkEvent::Arrived)),
            Walking::Unreachable => self.events.push((id, WalkEvent::Unreachable)),
            _ => {}
        }
    }

    /// How far the surfaces have got: changes of them so far, and tiles that wait.
    pub fn built(&self) -> (u64, usize) {
        let meshes = self.meshes().iter();
        let each = meshes.map(|mesh| (mesh.revision(), mesh.pending_tiles()));
        each.fold((0, 0), |all, one| (all.0 + one.0, all.1 + one.1))
    }

    /// Where the built tiles are kept.
    pub fn kept(&self) -> Option<&Arc<Tiles>> {
        self.kept.as_ref()
    }

    /// Takes a walker out of the crowd and forgets what it was told about going.
    fn halt(&mut self, id: EntityId) {
        if let Some(crowd) = &mut self.crowd {
            crowd.stop(id);
        }
        if let Some(walker) = self.walkers.get_mut(&id) {
            walker.sent = None;
            walker.ride = None;
        }
    }

    fn set_goal(&mut self, id: EntityId, goal: WalkGoal, group: bool) {
        // A script may say where to go in every step, to what moves. The walker then goes on as
        // it was, and what it knows about the way stays: whether there is one, too.
        let goes_on = !group
            && self.walkers.get(&id).is_some_and(|walker| {
                !walker.group
                    && walker
                        .goal
                        .as_ref()
                        .is_some_and(|old| goes_on(old.to, goal.to))
            });
        if !goes_on {
            self.halt(id);
        }
        if let Some(walker) = self.walkers.get_mut(&id) {
            walker.goal = Some(goal);
            walker.group = group;
            if !goes_on {
                walker.state = Walking::Planning;
            }
            walker.driving = true;
            walker.faced = None;
            walker.turned = false;
        }
    }
}

impl World {
    /// The surfaces of the level, once everything that is there from the start is in the world.
    pub(super) fn walk_begin(&mut self) -> Result<(), String> {
        self.walk_flood(true);
        let Surfaces::Collecting(mut changes) = std::mem::take(&mut self.walk.surfaces) else {
            return Ok(());
        };
        if let (Some(land), Some(terrain)) = (&self.level.land, &self.level.document.terrain) {
            self.walk.wide = Some(Wide::new(land.clone(), terrain.size));
            let grove = self.planted.grove.clone();
            self.walk.routes = Some(Routes::new(land.clone(), terrain.size, grove));
            for change in &changes {
                self.walk.map_changed(change);
            }
        }
        let (sizes, pool) = (self.walk.sizes.clone(), self.pool.clone());
        if self.walk.cell.is_some() {
            self.walk.terrain = self.level.ground.clone().map(Arc::new);
            let mut meshes = meshes(&sizes, &pool)?;
            keep_in(&mut meshes, self.walk.kept.as_ref());
            for change in &changes {
                apply(&mut meshes, change)?;
            }
            self.walk.surfaces = Surfaces::Ready(meshes, None);
            return Ok(());
        }
        let terrain = self.level.ground.clone();
        if let Some(grove) = self.planted.grove.as_ref().filter(|_| terrain.is_some()) {
            for (_, lot, area) in lots(grove.size(), &plants::Area::ALL) {
                changes.push(planted(lot, &area, grove)?);
            }
        }
        let (kept, filter) = (self.walk.kept.clone(), self.walk.filter.clone());
        self.walk.surfaces = if self.stream.is_smooth() {
            let work = move || whole(&sizes, pool, changes, terrain, kept.as_ref(), &filter);
            Surfaces::Building(self.crew.run(work), Vec::new())
        } else {
            let meshes = whole(&sizes, pool, changes, terrain, kept.as_ref(), &filter)?;
            Surfaces::Ready(meshes, None)
        };
        Ok(())
    }

    fn solid_of(&self, collider: &Collider, at: Transform) -> Option<Arc<Geometry>> {
        ground::solid(collider, at, self.mesh_of(collider)).map(Arc::new)
    }

    fn mesh_of(&self, collider: &Collider) -> Option<&Mesh> {
        match &collider.shape {
            Shape::Mesh(asset) => self.assets.model(asset).map(|model| &*model.solid),
            _ => None,
        }
    }

    fn walk_change(&mut self, change: Change) {
        if let Err(error) = self.walk.change(change, false) {
            self.log(game_script::LogLevel::Error, &error);
        }
    }

    /// A change that comes of what happens in the game, not of what the level puts there.
    fn walk_played(&mut self, change: Change) {
        if let Err(error) = self.walk.change(change, true) {
            self.log(game_script::LogLevel::Error, &error);
        }
    }

    /// Takes new entities into account.
    pub(super) fn walk_added(&mut self, ids: &[EntityId]) {
        if self.walk.off() {
            return;
        }
        for &id in ids {
            let Some(entity) = self.entities.get(id) else {
                continue;
            };
            let parts = &entity.components;
            let at = entity.world();
            let link = parts
                .nav_link
                .as_ref()
                .map(|link| ground::link(link, at, &self.walk.areas));
            let volume = parts
                .nav_volume
                .as_ref()
                .map(|volume| ground::volume(volume, at, &self.walk.areas));
            let collider = parts
                .collider
                .clone()
                .filter(|collider| collider.body != Body::Sensor);
            let walks = parts.walker.is_some()
                && matches!(
                    collider.as_ref().map(|c| c.body),
                    Some(Body::Character { .. } | Body::Kinematic)
                );
            let (has_link, has_volume) = (link.is_some(), volume.is_some());
            let mut geometry = None;
            if walks && let Some(collider) = collider.clone() {
                let bounds = Bounds::of(&collider, at.scale, self.mesh_of(&collider));
                self.walk.walkers.insert(
                    id,
                    Walker {
                        collider,
                        scale: at.scale,
                        bounds,
                        goal: None,
                        state: Walking::Idle,
                        agent: false,
                        params: None,
                        sent: None,
                        group: false,
                        driving: false,
                        faced: None,
                        turned: false,
                        ride: None,
                        partial: false,
                        speed_given: -1.0,
                    },
                );
            }
            let collider = collider.filter(|_| !walks);
            if let Some(collider) = &collider
                && matches!(collider.body, Body::Static | Body::Kinematic)
            {
                geometry = self.solid_of(collider, at);
            }
            if collider.is_some() || has_link || has_volume {
                let ground = geometry.is_some();
                let thing = Thing {
                    collider,
                    pose: at,
                    ground,
                    still: REST_STEPS,
                    link: has_link,
                    volume: has_volume,
                };
                if (thing.collider.as_ref()).is_some_and(|collider| collider.body != Body::Static) {
                    self.walk.loose.insert(id);
                }
                self.walk.things.insert(id, thing);
            }
            if let Some(geometry) = geometry {
                self.walk_change(Change::Source(id, Some(geometry)));
            }
            if let Some(link) = link {
                self.walk_change(Change::Link(id, Some(link)));
            }
            if let Some(volume) = volume {
                self.walk_change(Change::Volume(id, Some(volume)));
            }
        }
    }

    pub(super) fn walk_removed(&mut self, id: EntityId) {
        if self.walk.off() {
            return;
        }
        self.walk.settling.remove(&id);
        self.walk.broken.remove(&id);
        if let Some(routes) = &mut self.walk.routes {
            routes.forget_walker(id);
        }
        if let Some(walker) = self.walk.walkers.remove(&id)
            && let Some(crowd) = &mut self.walk.crowd
        {
            if walker.agent {
                crowd.remove(id);
            }
            crowd.remove_obstacle(id);
        }
        self.walk.loose.remove(&id);
        let Some(thing) = self.walk.things.remove(&id) else {
            return;
        };
        if let Some(crowd) = &mut self.walk.crowd {
            crowd.remove_obstacle(id);
        }
        if thing.ground {
            self.walk_played(Change::Source(id, None));
        }
        if thing.link {
            self.walk_played(Change::Link(id, None));
        }
        if thing.volume {
            self.walk_played(Change::Volume(id, None));
        }
    }

    /// Looks at what the last step moved, before the next one forgets it.
    pub(super) fn walk_observe(&mut self) {
        profiler::zone!("navigation: what moved");
        if self.walk.off() {
            return;
        }
        self.walk_flood(false);
        let moved: Vec<(EntityId, Transform)> = self
            .entities
            .moved()
            .filter(|(id, _)| self.walk.things.contains_key(id))
            .map(|(id, entity)| (id, entity.world()))
            .collect();
        for (id, at) in moved {
            let Some(thing) = self.walk.things.get_mut(&id) else {
                continue;
            };
            if thing.pose == at {
                continue;
            }
            thing.pose = at;
            if let Some(parts) = self.walk.broken.get_mut(&id) {
                // Looked at again soon, with all its parts.
                *parts = Some(Vec::new());
                continue;
            }
            let (link, volume) = (thing.link, thing.volume);
            let mut ground = None;
            if thing.kinematic() {
                // Away with it until it rests again.
                if std::mem::take(&mut thing.ground) {
                    ground = Some(None);
                }
                thing.still = 0;
                self.walk.settling.insert(id);
            } else if thing.ground
                && let Some(collider) = thing.collider.clone()
            {
                ground = Some(self.solid_of(&collider, at));
            }
            if let Some(ground) = ground {
                self.walk_played(Change::Source(id, ground));
            }
            let Some(entity) = self.entities.get(id) else {
                continue;
            };
            let parts = &entity.components;
            let link = parts
                .nav_link
                .as_ref()
                .filter(|_| link)
                .map(|link| ground::link(link, at, &self.walk.areas));
            let volume = parts
                .nav_volume
                .as_ref()
                .filter(|_| volume)
                .map(|volume| ground::volume(volume, at, &self.walk.areas));
            if let Some(link) = link {
                self.walk_played(Change::Link(id, Some(link)));
            }
            if let Some(volume) = volume {
                self.walk_played(Change::Volume(id, Some(volume)));
            }
        }
    }

    /// Something came apart: from now on the surfaces have those of its parts that are at rest.
    pub(super) fn walk_broken(&mut self, id: EntityId) {
        if let Some(thing) = self.walk.things.get_mut(&id) {
            thing.ground = true;
            self.walk.settling.remove(&id);
            self.walk.broken.insert(id, None);
            if let Some(crowd) = &mut self.walk.crowd {
                crowd.remove_obstacle(id);
            }
        }
    }

    /// Follows the parts of what is broken: at once when it breaks, then now and then, for most of
    /// them soon lie still.
    fn walk_rubble(&mut self) {
        let looks = self.walk.steps.is_multiple_of(LOOK_EVERY);
        let mut changed = Vec::new();
        for (&id, before) in &mut self.walk.broken {
            if !looks && before.is_some() {
                continue;
            }
            let now = self.bodies.resting(id);
            if before.as_ref() != Some(&now) {
                changed.push((id, ground::rubble(&self.bodies.hulls(id, &now))));
                *before = Some(now);
            }
        }
        for (id, geometry) in changed {
            self.walk_played(Change::Source(id, Some(Arc::new(geometry))));
        }
    }

    /// One step of walking. What scripts say in this step comes after it and wins.
    /// `done` is told what each part of the work was, for a count of what a step costs.
    pub(super) fn walk_step(
        &mut self,
        scripts: &ScriptRuntime,
        done: &mut dyn FnMut(&'static str),
    ) -> Result<(), String> {
        if self.walk.off() {
            return Ok(());
        }
        self.walk_settle();
        self.walk_rubble();
        self.walk_load()?;
        self.walk_ground();
        self.walk_build()?;
        done("navigation: surfaces");
        self.walk_obstacles();
        let ids: Vec<EntityId> = self.walk.walkers.keys().copied().collect();
        for &id in &ids {
            self.walk_prepare(id);
        }
        if let Err(error) = self.walk_routes() {
            let text = format!("navigation: {error}");
            self.log(game_script::LogLevel::Error, &text);
        }
        if let (Surfaces::Ready(meshes, _), Some(crowd)) =
            (&self.walk.surfaces, &mut self.walk.crowd)
        {
            crowd.step(meshes, STEP as f32);
        }
        done("navigation: ways and steering");
        if let Surfaces::Ready(meshes, _) = &self.walk.surfaces {
            self.walk.asked.look(meshes);
        }
        done("navigation: ways scripts asked for");
        for &id in &ids {
            self.walk_apply(id, scripts)?;
        }
        self.walk.steps = self.walk.steps.wrapping_add(1);
        done("navigation: walkers");
        Ok(())
    }

    /// Kinematic things that have rested become ground.
    fn walk_settle(&mut self) {
        let waiting: Vec<EntityId> = self.walk.settling.iter().copied().collect();
        for id in waiting {
            let Some(thing) = self.walk.things.get_mut(&id) else {
                self.walk.settling.remove(&id);
                continue;
            };
            thing.still += 1;
            if thing.still < REST_STEPS {
                continue;
            }
            self.walk.settling.remove(&id);
            let Some(collider) = thing.collider.clone() else {
                continue;
            };
            let at = thing.pose;
            let Some(geometry) = self.solid_of(&collider, at) else {
                continue;
            };
            if let Some(thing) = self.walk.things.get_mut(&id) {
                thing.ground = true;
            }
            if let Some(crowd) = &mut self.walk.crowd {
                crowd.remove_obstacle(id);
            }
            self.walk_played(Change::Source(id, Some(geometry)));
        }
    }

    /// Puts the terrain of the loaded parts into the surfaces, one part at a time, and takes away
    /// that of the others.
    fn walk_load(&mut self) -> Result<(), String> {
        let Some(size) = self.walk.cell else {
            return Ok(());
        };
        let Some(terrain) = self.walk.terrain.clone() else {
            // Nothing to cut: what stands in a part comes and goes with its group.
            let all = self.stream.seen_from().flat_map(|(at, reach)| {
                Area::around(at, reach)
                    .cells(size)
                    .filter(move |&cell| Area::of_cell(cell, size).distance(at) <= reach)
            });
            self.walk.squares = all.collect();
            return Ok(());
        };
        let seen: Vec<(Vec3, f32)> = self.stream.seen_from().collect();
        let near = |cell: Cell, more: f32| {
            let area = Area::of_cell(cell, size);
            seen.iter()
                .any(|&(at, reach)| area.distance(at) <= reach + more)
        };
        if self.walk.steps.is_multiple_of(LOOK_EVERY) {
            let gone: Vec<Cell> = self
                .walk
                .squares
                .iter()
                .copied()
                .filter(|&cell| !near(cell, size / 2.0))
                .collect();
            for cell in gone {
                self.walk.squares.remove(&cell);
                self.walk_change(Change::Source(square_source(cell), None));
                self.walk_change(Change::Source(square_source(cell) | POSTS, None));
            }
        }
        if let Some((cell, cut)) = &self.walk.cutting {
            let cell = *cell;
            if let Some(laid) = cut.poll() {
                self.walk.cutting = None;
                self.walk_square(cell, laid??);
            }
            return Ok(());
        }
        // The nearest of those that are missing.
        let mut next: Option<(f32, Cell)> = None;
        for &(at, reach) in &seen {
            for cell in Area::around(at, reach).cells(size) {
                let away = Area::of_cell(cell, size).distance(at);
                if away <= reach
                    && !self.walk.squares.contains(&cell)
                    && next.is_none_or(|(best, other)| (away, cell) < (best, other))
                {
                    next = Some((away, cell));
                }
            }
        }
        let Some((_, cell)) = next else {
            return Ok(());
        };
        let sorters = self.walk.sorters();
        let cut = move || {
            let ground = ground::terrain(&terrain, Some(Area::of_cell(cell, size)));
            sort(&sorters, ground)
        };
        if self.stream.is_smooth() {
            self.walk.cutting = Some((cell, self.crew.run(cut)));
        } else {
            self.walk_square(cell, cut()?);
        }
        Ok(())
    }

    /// Large ground is in the surfaces where it is there to stand on.
    fn walk_ground(&mut self) {
        let (Some(solid), Surfaces::Ready(meshes, _)) = (&self.solid, &self.walk.surfaces) else {
            return;
        };
        let Some(wide) = &mut self.walk.wide else {
            return;
        };
        let walkers = self.walk.walkers.keys();
        let walkers = walkers.filter_map(|&id| Some(self.entities.get(id)?.world().translation));
        let seen = self.stream.seen_from().map(|(at, _)| at);
        let places: Vec<Vec3> = walkers.chain(seen).collect();
        let away = |key| {
            let ways = places.iter().map(|&at| solid.away(key, at));
            ways.fold(f32::MAX, f32::min)
        };
        let run = |work: Work| self.crew.run(work);
        let sorters: Vec<Sorter> = meshes.iter().map(NavMesh::sorter).collect();
        let next = if self.stream.is_smooth() {
            wide.follow(solid.there(), PIECES_PER_STEP, away, &sorters, Some(&run))
        } else {
            wide.follow(solid.there(), usize::MAX, away, &sorters, None)
        };
        for piece in next.gone {
            self.walk_change(Change::Source(square_source(piece), None));
            self.walk_change(Change::Source(square_source(piece) | POSTS, None));
        }
        for (piece, laid) in next.new {
            self.walk_lay(square_source(piece), laid);
            self.walk_plant(piece, false);
        }
        if let Some(problem) = next.problem {
            let text = format!("navigation: {problem}");
            self.log(game_script::LogLevel::Error, &text);
        }
    }

    /// Where walkers need ground that would not fall without it.
    pub(super) fn walk_standers(&self) -> impl Iterator<Item = Vec3> {
        let walkers = self.walk.walkers.iter();
        let own = walkers
            .filter(|(id, walker)| walker.collider.body == Body::Kinematic && self.thinks(**id));
        own.filter_map(|(id, _)| Some(self.entities.get(*id)?.world().translation))
    }

    fn walk_square(&mut self, cell: Cell, laid: Laid) {
        self.walk.squares.insert(cell);
        self.walk_lay(square_source(cell), laid);
        self.walk_plant(cell, false);
    }

    /// Puts what stands on a square of the ground into the surfaces.
    fn walk_plant(&mut self, square: Cell, of_play: bool) {
        let Some(grove) = &self.planted.grove else {
            return;
        };
        let area = match (&self.walk.wide, self.walk.cell) {
            (Some(wide), _) => wide.raster().area(square),
            (None, Some(size)) => Area::of_cell(square, size).into(),
            (None, None) => return,
        };
        match planted(square, &area, grove) {
            Ok(change) if of_play => self.walk_played(change),
            Ok(change) => self.walk_change(change),
            Err(error) => {
                self.log(
                    game_script::LogLevel::Error,
                    &format!("navigation: {error}"),
                );
            }
        }
    }

    /// Looks again at what stands in an area.
    pub(super) fn walk_replant(&mut self, area: &plants::Area) -> Result<(), String> {
        if self.walk.off() {
            return Ok(());
        }
        if let Some(routes) = &mut self.walk.routes {
            let [x, z] = [area.x, area.z].map(|ends| ends.map(|v| v as f32));
            routes.forget([x[0], z[0]], [x[1], z[1]]);
        }
        let squares: Vec<Cell> = match (&self.walk.wide, self.walk.cell) {
            (Some(wide), _) => wide.pieces().collect(),
            (None, Some(_)) => self.walk.squares.iter().copied().collect(),
            (None, None) => {
                let Some(grove) = &self.planted.grove else {
                    return Ok(());
                };
                let lots = lots(grove.size(), area);
                let all = lots.map(|(_, lot, area)| planted(lot, &area, grove));
                for change in all.collect::<Result<Vec<_>, _>>()? {
                    self.walk_played(change);
                }
                return Ok(());
            }
        };
        for square in squares {
            let place: plants::Area = match (&self.walk.wide, self.walk.cell) {
                (Some(wide), _) => wide.raster().area(square),
                (None, size) => Area::of_cell(square, size.unwrap_or(1.0)).into(),
            };
            if place.meets(area) {
                self.walk_plant(square, true);
            }
        }
        Ok(())
    }

    /// Puts ground into the surfaces it was sorted for.
    fn walk_lay(&mut self, id: u64, laid: Laid) {
        let Surfaces::Ready(meshes, _) = &mut self.walk.surfaces else {
            return;
        };
        let mut done = Ok(());
        for (mesh, sorted) in meshes.iter_mut().zip(laid) {
            done = done.and(mesh.set_sorted(id, sorted));
        }
        if let Err(error) = done {
            let text = format!("navigation of the ground: {error}");
            self.log(game_script::LogLevel::Error, &text);
        }
    }

    /// Takes what was built beside the game, and builds what is waiting.
    fn walk_build(&mut self) -> Result<(), String> {
        let near: Vec<Vec3> = self
            .walk
            .walkers
            .keys()
            .filter_map(|&id| Some(self.entities.get(id)?.world().translation))
            .collect();
        match &mut self.walk.surfaces {
            Surfaces::Building(task, later) => {
                let Some(built) = task.poll() else {
                    return Ok(());
                };
                let mut meshes = built.and_then(|built| built)?;
                for (change, of_play) in later.iter() {
                    apply_in_game(&mut meshes, change, *of_play)?;
                }
                self.walk.surfaces = Surfaces::Ready(meshes, None);
            }
            Surfaces::Ready(meshes, task) => {
                let finished = task.as_mut().and_then(|running| running.poll());
                if let Some(built) = finished {
                    for (index, tiles) in built? {
                        if let Some(mesh) = meshes.get_mut(index) {
                            mesh.install_built(tiles);
                        }
                    }
                    *task = None;
                }
                if !self.stream.is_smooth() {
                    for mesh in meshes {
                        let (jobs, _) = mesh.take_jobs(TILES_PER_STEP, &near);
                        let built = mesh.build_jobs(jobs);
                        mesh.install_built(built);
                    }
                    return Ok(());
                }
                for mesh in meshes.iter_mut() {
                    let (jobs, _) = mesh.take_played_jobs(TILES_AT_ONCE, &near);
                    let built = mesh.build_jobs(jobs);
                    mesh.install_built(built);
                }
                if task.is_some() {
                    return Ok(());
                }
                let mut batch = Vec::new();
                for (index, mesh) in meshes.iter_mut().enumerate() {
                    let (jobs, _) = mesh.take_jobs(TILES_BESIDE, &near);
                    if !jobs.is_empty() {
                        batch.push((index, jobs));
                    }
                }
                if !batch.is_empty() {
                    let pool = self.pool.clone();
                    *task = Some(self.crew.run(move || {
                        batch
                            .into_iter()
                            .map(|(index, jobs)| (index, pool.map(jobs, |job| job.build())))
                            .collect()
                    }));
                }
            }
            Surfaces::None | Surfaces::Collecting(_) => {}
        }
        Ok(())
    }

    /// Whether this computer decides where a walker goes.
    pub(super) fn thinks(&self, id: EntityId) -> bool {
        self.party.side.server || self.is_local(id)
    }

    fn walk_obstacles(&mut self) {
        let Some(crowd) = &mut self.walk.crowd else {
            return;
        };
        for &id in &self.walk.loose {
            let thing = self.walk.things.get(&id).filter(|thing| thing.in_the_way());
            let Some(collider) = thing.and_then(|thing| thing.collider.as_ref()) else {
                continue;
            };
            let Some(entity) = self.entities.get(id) else {
                continue;
            };
            let at = entity.world();
            let mesh = match &collider.shape {
                Shape::Mesh(asset) => self.assets.model(asset).map(|model| &*model.solid),
                _ => None,
            };
            let bounds = Bounds::of(collider, at.scale, mesh);
            let upright = matches!(collider.body, Body::Character { .. });
            let velocity = self.bodies.velocity(id).unwrap_or(Vec3::ZERO);
            crowd.set_obstacle(
                id,
                bounds.feet(at, upright),
                velocity,
                bounds.radius().max(0.01),
                (bounds.half.y * 2.0).max(0.01),
            );
        }
    }

    /// Where the walker stands.
    fn feet_of(&self, walker: &Walker, entity: &Entity) -> Vec3 {
        let upright = matches!(walker.collider.body, Body::Character { .. });
        walker.bounds.feet(entity.world(), upright)
    }

    /// The bottom of the entity a walker is sent to, and how wide it is.
    fn target_of(&self, id: EntityId) -> Option<(Vec3, f32)> {
        let Some(entity) = self.entities.get(id) else {
            return self.place_of(id).map(|at| (at, 0.0));
        };
        let at = entity.world();
        let Some(collider) = &entity.components.collider else {
            return Some((at.translation, 0.0));
        };
        let bounds = Bounds::of(collider, at.scale, self.mesh_of(collider));
        let upright = matches!(collider.body, Body::Character { .. });
        Some((bounds.feet(at, upright), bounds.radius()))
    }

    /// The bottom of an entity, and how high its middle is above that.
    pub(super) fn footing(&self, id: EntityId) -> Option<(Vec3, f32)> {
        let entity = self.entities.get(id)?;
        let at = entity.world();
        let Some(collider) = &entity.components.collider else {
            return Some((at.translation, 0.0));
        };
        let bounds = Bounds::of(collider, at.scale, self.mesh_of(collider));
        let upright = matches!(collider.body, Body::Character { .. });
        Some((bounds.feet(at, upright), bounds.half.y))
    }

    /// The underside of a collider that stands there, as discs.
    pub(super) fn underside(&self, collider: &Collider, at: Transform) -> Vec<(Vec3, f32)> {
        let bounds = Bounds::of(collider, at.scale, self.mesh_of(collider));
        let upright = matches!(collider.body, Body::Character { .. });
        bounds.underside(at, upright)
    }

    /// Some places that can be walked to from `around`, at most `radius` away.
    pub(super) fn places_around(
        &self,
        around: Vec3,
        radius: f32,
        count: usize,
        rng: &mut foundation::rng::Rng,
        size: Option<&str>,
    ) -> Vec<Vec3> {
        // A size that is not there was refused with the level.
        let Ok(Some((mesh, from))) = self.ground_near(around, size) else {
            return Vec::new();
        };
        let filter = &self.walk.filter;
        let found = mesh.random_reachable_points(from, radius, count, rng, filter);
        found.into_iter().map(|found| found.position).collect()
    }

    /// The ground at the height of `at` that is closest to it, or `at` if there is none near.
    fn ground_beside(&self, size: usize, at: Vec3, wide: f32) -> Vec3 {
        let found = self.walk.meshes().get(size).and_then(|mesh| {
            let shape = mesh.shape();
            let across = wide + 2.0 * shape.radius + 0.5;
            let extent = Vec3::new(across, shape.max_climb + 0.1, across);
            mesh.nearest(at, extent, &self.walk.filter)
        });
        found.map_or(at, |found| found.position)
    }

    /// The nearest place to `to` that is loaded on the way there, and whether it is not `to`.
    fn towards(&self, size: usize, from: Vec3, to: Vec3) -> (Vec3, bool) {
        let wide = self.walk.wide.as_ref();
        let (step, reach) = match (self.walk.cell, wide) {
            // On a slope as steep as walkers can walk, that is still as high as wide.
            (_, Some(_)) => (GROUND_STEP, Vec3::new(4.0, 6.0, 4.0) * GROUND_STEP),
            (Some(cell), None) => {
                let step = (cell / 4.0).max(1.0);
                (step, Vec3::new(step, cell, step))
            }
            (None, None) => return (to, false),
        };
        // Two tiles of large ground may be there and nothing between them.
        if wide.is_none() && self.walk.is_loaded(to) {
            return (to, false);
        }
        let way = to - from;
        let count = (way.length() / step).ceil() as u32;
        let mut last = from;
        let mut whole = true;
        for n in 1..=count {
            let next = from + way * (n as f32 / count as f32);
            if !self.walk.is_loaded(next) {
                whole = false;
                break;
            }
            last = next;
        }
        if whole {
            return (to, false);
        }
        if let Some(height) = wide.and_then(|wide| wide.height(last)) {
            last.y = height;
        }
        let ground = self
            .walk
            .meshes()
            .get(size)
            .and_then(|mesh| mesh.nearest(last, reach, &self.walk.filter));
        (ground.map_or(last, |found| found.position), true)
    }

    /// What the map of long ways says about where a walker should head.
    fn walk_route(&mut self, id: EntityId, size: usize, feet: Vec3, to: Vec3) -> Aim {
        let walk = &mut self.walk;
        let Some(routes) = &mut walk.routes else {
            return Aim::Own;
        };
        let state = walk.crowd.as_ref().and_then(|crowd| crowd.state(id));
        let lost = state.is_some_and(|state| state.status == Status::Unreachable);
        let wide = walk.wide.as_ref();
        let loaded = |at: Vec3| wide.is_none_or(|wide| wide.holds(at));
        routes.aim(id, size, feet, to, lost, loaded)
    }

    /// Looks for the long ways that walkers asked for.
    fn walk_routes(&mut self) -> Result<(), String> {
        let walk = &mut self.walk;
        let (Some(routes), Surfaces::Ready(meshes, _)) = (&mut walk.routes, &walk.surfaces) else {
            return Ok(());
        };
        let crew = self.stream.is_smooth().then_some(&*self.crew);
        let takes = |source: u64| source & (SQUARES | POSTS) == 0;
        let surveyor = |size: usize| {
            let mesh = meshes.get(size)?;
            let cell = 2.0 * mesh.settings().cell_size;
            let climb = mesh.shape().max_climb;
            Some((mesh.surveyor(takes, walk.filter.clone()), cell, climb))
        };
        routes.step(crew, surveyor, &walk.filter)
    }

    /// Tells the crowd about a walker: what it is like, where it is and where it should go.
    fn walk_prepare(&mut self, id: EntityId) {
        let Some(entity) = self.entities.get(id) else {
            return;
        };
        let at = entity.world();
        let Some(walker) = self.walk.walkers.get(&id) else {
            return;
        };
        let resized = walker.scale != at.scale;
        if resized {
            let collider = walker.collider.clone();
            let bounds = Bounds::of(&collider, at.scale, self.mesh_of(&collider));
            if let Some(walker) = self.walk.walkers.get_mut(&id) {
                walker.scale = at.scale;
                walker.bounds = bounds;
            }
        }
        let thinks = self.thinks(id);
        let Some(entity) = self.entities.get(id) else {
            return;
        };
        let Some(walker) = self.walk.walkers.get(&id) else {
            return;
        };
        let Some(own) = entity.components.walker.clone() else {
            return;
        };
        let feet = self.feet_of(walker, entity);
        let velocity = self.bodies.velocity(id).unwrap_or(Vec3::ZERO);
        let radius = walker.bounds.radius().clamp(0.01, 100.0);
        let height = (walker.bounds.half.y * 2.0).clamp(0.01, 1000.0);
        let (goal, agent) = (walker.goal.clone(), walker.agent);
        if !thinks {
            // Another computer moves it, and here it is only in the way.
            if let Some(crowd) = &mut self.walk.crowd {
                if agent {
                    crowd.remove(id);
                }
                crowd.set_obstacle(id, feet, velocity, radius, height);
            }
            if let Some(walker) = self.walk.walkers.get_mut(&id) {
                walker.agent = false;
                walker.sent = None;
                walker.driving = false;
            }
            return;
        }
        let name = goal.as_ref().and_then(|goal| goal.options.size.as_deref());
        let size = self.walk.size_index(name.or(own.size.as_deref()));
        let size = size.unwrap_or(0);
        let speed = goal.as_ref().and_then(|goal| goal.options.speed);
        let arrive = goal.as_ref().and_then(|goal| goal.options.arrive);
        let params = AgentParams {
            surface: size,
            radius,
            height,
            max_speed: speed.unwrap_or(own.speed),
            max_acceleration: own.acceleration,
            arrive_distance: ARRIVE,
            priority: own.priority,
            filter: self.walk.filter.clone(),
        };
        let ready = matches!(self.walk.surfaces, Surfaces::Ready(..));
        if let (Some(crowd), Some(walker)) = (&mut self.walk.crowd, self.walk.walkers.get_mut(&id))
        {
            if !walker.agent {
                crowd.remove_obstacle(id);
                walker.agent = crowd.add(id, params.clone(), feet).is_ok();
                walker.sent = None;
            } else if walker.params.as_ref().is_none_or(|old| {
                (old.surface, old.radius, old.height, old.max_speed)
                    != (
                        params.surface,
                        params.radius,
                        params.height,
                        params.max_speed,
                    )
            }) {
                // The walker fits the crowd, or it could not have been added.
                let _ = crowd.set_params(id, params.clone());
            }
            walker.params = Some(params);
            crowd.set_state(id, feet, velocity);
        }
        let Some(goal) = goal else {
            return;
        };
        if !ready {
            self.walk.set_state(id, Walking::Planning);
            return;
        }
        let (target, wide) = match goal.to {
            GoalTo::Target(WalkTarget::Point(point)) => (Some(point), 0.0),
            GoalTo::Target(WalkTarget::Entity(other)) | GoalTo::Follow(other, _) => {
                match self.target_of(other) {
                    Some((point, wide)) => (Some(point), wide),
                    None => (None, 0.0),
                }
            }
        };
        let Some(target) = target else {
            // What it was to go to is gone.
            self.walk.halt(id);
            if let Some(walker) = self.walk.walkers.get_mut(&id) {
                walker.goal = None;
            }
            self.walk.set_state(id, Walking::Unreachable);
            return;
        };
        // What it goes to may itself stand in the way. The ground beside it will do then.
        let spot = match goal.to {
            GoalTo::Target(WalkTarget::Point(_)) => target,
            _ => self.ground_beside(size, target, wide),
        };
        let (mut spot, partial) = match self.walk_route(id, size, feet, spot) {
            Aim::Own => self.towards(size, feet, spot),
            Aim::Way { spot: way, partial } => {
                let ground = partial.then(|| self.walk.meshes().get(size)).flatten();
                let reach = Vec3::new(2.0, 4.0, 2.0);
                let found = ground.and_then(|mesh| mesh.nearest(way, reach, &self.walk.filter));
                (found.map_or(way, |found| found.position), partial)
            }
            Aim::None => {
                self.walk.halt(id);
                if let Some(walker) = self.walk.walkers.get_mut(&id) {
                    walker.goal = None;
                }
                self.walk.set_state(id, Walking::Unreachable);
                return;
            }
        };
        if let Some(walker) = self.walk.walkers.get_mut(&id) {
            walker.partial = partial;
            // The end of the ground is only roughly known, and looks a little different from
            // everywhere. That is no reason to look for another way.
            if self.walk.wide.is_some()
                && partial
                && let Some(sent) = walker.sent
                && sent.distance(spot) < 2.0 * GROUND_STEP
                && across(sent, feet) > 3.0 * GROUND_STEP
            {
                spot = sent;
            }
        }
        let level = (feet.y - target.y).abs() < height;
        let reach = match goal.to {
            GoalTo::Target(WalkTarget::Point(_)) => arrive.unwrap_or(ARRIVE),
            GoalTo::Target(WalkTarget::Entity(_)) => arrive.unwrap_or(radius + wide + 0.1),
            GoalTo::Follow(_, away) => away + radius + wide,
        };
        let following = matches!(goal.to, GoalTo::Follow(..));
        let grouped = self.walk.walkers.get(&id).is_some_and(|w| w.group);
        let there = !partial && !grouped && level && across(feet, target) <= reach;
        let riding = self.walk.walkers.get(&id).is_some_and(|w| w.ride.is_some());
        if there && !riding {
            self.walk.halt(id);
            if !following && let Some(walker) = self.walk.walkers.get_mut(&id) {
                walker.goal = None;
            }
            self.walk.set_state(id, Walking::Arrived);
            return;
        }
        if let (Some(crowd), Some(walker)) = (&mut self.walk.crowd, self.walk.walkers.get_mut(&id))
            && walker.sent.is_none_or(|sent| sent.distance(spot) > 0.05)
            && crowd.move_to(id, spot)
        {
            walker.sent = Some(spot);
        }
    }

    /// Moves a walker as the crowd says.
    fn walk_apply(&mut self, id: EntityId, scripts: &ScriptRuntime) -> Result<(), String> {
        if !self.thinks(id) {
            return Ok(());
        }
        let Some(state) = self.walk.crowd.as_ref().and_then(|c| c.state(id)) else {
            return Ok(());
        };
        let Some(walker) = self.walk.walkers.get(&id) else {
            return Ok(());
        };
        let goal = walker.goal.clone();
        let feet = self.entities.get(id);
        let feet = feet.map(|entity| self.feet_of(walker, entity));
        let lost = matches!(state.status, Status::Unreachable | Status::OffMesh);
        // It may stand where its own ground has not come yet.
        let waiting = feet.is_some_and(|feet| {
            lost && (!self.walk.is_loaded(feet) || self.walk.pending(walker, feet))
        });
        // Before the surfaces are there, the crowd cannot tell anything.
        let ready = matches!(self.walk.surfaces, Surfaces::Ready(..));
        if let Some(goal) = &goal
            && ready
            && walker.sent.is_some()
        {
            let partial = walker.partial;
            let now = match state.status {
                Status::Idle => None,
                Status::Planning => Some(Walking::Planning),
                Status::Moving => Some(Walking::Walking),
                Status::Arrived if partial => Some(Walking::Planning),
                Status::Arrived => {
                    if !matches!(goal.to, GoalTo::Follow(..))
                        && let Some(walker) = self.walk.walkers.get_mut(&id)
                    {
                        walker.goal = None;
                    }
                    Some(Walking::Arrived)
                }
                Status::Unreachable | Status::OffMesh if partial || waiting => {
                    Some(Walking::Planning)
                }
                Status::Unreachable | Status::OffMesh => Some(Walking::Unreachable),
                Status::OnLink => Some(Walking::OnLink),
            };
            if let Some(now) = now {
                self.walk.set_state(id, now);
            }
        }
        let hop = state.link.filter(|_| state.status == Status::OnLink);
        let mut wanted = Vec3::new(state.wanted.x, 0.0, state.wanted.z);
        let speed = self
            .walk
            .walkers
            .get(&id)
            .and_then(|walker| walker.params.as_ref())
            .map_or(0.0, |params| params.max_speed);
        match hop {
            Some(hop) => {
                wanted = Vec3::ZERO;
                self.walk_across(id, hop.from, hop.to, speed, scripts)?;
            }
            None => {
                if let Some(walker) = self.walk.walkers.get_mut(&id) {
                    walker.ride = None;
                }
            }
        }
        let riding = self
            .walk
            .walkers
            .get(&id)
            .and_then(|walker| walker.ride.as_ref())
            .map(|ride| (ride.scripted, ride.to - ride.from));
        if let Some((false, way)) = riding {
            self.walk_face(id, way)?;
        } else if wanted.length() > 0.25 {
            self.walk_face(id, wanted)?;
        }
        self.walk_drive(id, wanted)?;
        let moving = match riding {
            Some((false, _)) => speed,
            _ => {
                let velocity = self.bodies.velocity(id).unwrap_or(Vec3::ZERO);
                velocity.x.hypot(velocity.z)
            }
        };
        self.walk_animate(id, moving)
    }

    fn walk_drive(&mut self, id: EntityId, wanted: Vec3) -> Result<(), String> {
        let Some(walker) = self.walk.walkers.get(&id) else {
            return Ok(());
        };
        if !walker.driving || walker.ride.is_some() {
            return Ok(());
        }
        let body = walker.collider.body;
        // Once it has come to rest without anywhere to go, it is left alone.
        let done = walker.goal.is_none() && wanted.length() < 0.01;
        let size = walker.params.as_ref().map_or(0, |params| params.surface);
        if matches!(body, Body::Character { .. }) {
            self.bodies.walk(id, wanted)?;
        } else {
            let mut velocity = wanted;
            // Kinematic walkers follow the height of the ground themselves.
            if let Some(entity) = self.entities.get(id) {
                let feet = self.feet_of(walker, entity);
                let ahead = feet + wanted * STEP as f32;
                let ground = self.walk.meshes().get(size).and_then(|mesh| {
                    let climb = mesh.shape().max_climb + 0.5;
                    let reach = Vec3::new(mesh.shape().radius, climb, mesh.shape().radius);
                    mesh.nearest(ahead, reach, &self.walk.filter)
                });
                if let Some(ground) = ground
                    && wanted.length() > 0.01
                {
                    velocity.y = ((ground.position.y - feet.y) / STEP as f32).clamp(-3.0, 3.0);
                }
            }
            self.bodies.set_velocity(id, velocity)?;
        }
        if done && let Some(walker) = self.walk.walkers.get_mut(&id) {
            walker.driving = false;
        }
        Ok(())
    }

    /// Takes a walker along a link, or lets its script do it.
    fn walk_across(
        &mut self,
        id: EntityId,
        from: Vec3,
        to: Vec3,
        speed: f32,
        scripts: &ScriptRuntime,
    ) -> Result<(), String> {
        let Some(walker) = self.walk.walkers.get_mut(&id) else {
            return Ok(());
        };
        if walker.ride.is_none() {
            let scripted = scripts.has_hook(id, "on_link");
            walker.ride = Some(Ride {
                from,
                to,
                done: 0.0,
                seconds: (from.distance(to) / speed.max(0.1)).max(0.2),
                scripted,
            });
            if scripted {
                self.walk.events.push((id, WalkEvent::Link { from, to }));
            }
            // Stop walking on the ground.
            self.walk_stand(id)?;
        }
        let Some(walker) = self.walk.walkers.get_mut(&id) else {
            return Ok(());
        };
        let Some(ride) = walker.ride.as_mut().filter(|ride| !ride.scripted) else {
            return Ok(());
        };
        ride.done = (ride.done + STEP as f32 / ride.seconds).min(1.0);
        let t = ride.done;
        let mut feet = ride.from.lerp(ride.to, t);
        // A jump goes up and comes down; a ladder goes straight.
        let level = across(ride.from, ride.to);
        if level > 0.5 {
            feet.y += 4.0 * t * (1.0 - t) * (level * 0.25).min(1.0);
        }
        let bounds = walker.bounds;
        let upright = matches!(walker.collider.body, Body::Character { .. });
        let Some(entity) = self.entities.get(id) else {
            return Ok(());
        };
        let now = entity.world();
        let moved = feet - bounds.feet(now, upright);
        let next = Transform::new(now.translation + moved, now.rotation, now.scale);
        self.walk_put(id, next, true)
    }

    fn walk_stand(&mut self, id: EntityId) -> Result<(), String> {
        let Some(walker) = self.walk.walkers.get(&id) else {
            return Ok(());
        };
        match walker.collider.body {
            Body::Character { .. } => self.bodies.walk(id, Vec3::ZERO),
            _ => self.bodies.set_velocity(id, Vec3::ZERO),
        }
    }

    /// Moves a walker to a place in the world, with what hangs on it.
    fn walk_put(&mut self, id: EntityId, world: Transform, jump: bool) -> Result<(), String> {
        let mut changed = Vec::new();
        (self.entities).place(id, world, |_, _| false, &mut changed);
        for part in changed {
            let Some(at) = self.entities.get(part).map(Entity::world) else {
                continue;
            };
            if jump {
                self.bodies.jump(part, at)?;
            } else {
                self.bodies.place(part, at)?;
            }
        }
        self.note(id);
        Ok(())
    }

    /// Turns a walker toward where it goes, unless its script has turned it.
    fn walk_face(&mut self, id: EntityId, direction: Vec3) -> Result<(), String> {
        let Some(entity) = self.entities.get(id) else {
            return Ok(());
        };
        let now = entity.world();
        let Some(walker) = self.walk.walkers.get_mut(&id) else {
            return Ok(());
        };
        if walker.turned || direction.x.hypot(direction.z) < 1.0e-3 || !walker.driving {
            return Ok(());
        }
        if walker
            .faced
            .is_some_and(|faced| !faced.approx_eq_rotation(now.rotation, 1.0e-3))
        {
            walker.turned = true;
            return Ok(());
        }
        let facing = heading(now.rotation.rotate_vec(-Vec3::Z));
        let tau = std::f32::consts::TAU;
        let mut turn = (heading(direction) - facing).rem_euclid(tau);
        if turn > std::f32::consts::PI {
            turn -= tau;
        }
        let most = TURN * STEP as f32;
        if turn.abs() < 1.0e-3 {
            walker.faced = Some(now.rotation);
            return Ok(());
        }
        let rotation = Quat::from_axis_angle(Vec3::Y, facing + turn.clamp(-most, most));
        walker.faced = Some(rotation);
        let next = Transform::new(now.translation, rotation, now.scale);
        self.walk_put(id, next, false)
    }

    /// Gives the animation graph of a walker its speed, if it has a number for it.
    fn walk_animate(&mut self, id: EntityId, speed: f32) -> Result<(), String> {
        let has = self
            .animations
            .get(&id)
            .is_some_and(|animation| animation.has_value("speed"));
        let Some(walker) = self.walk.walkers.get_mut(&id) else {
            return Ok(());
        };
        if !has || !walker.driving || (walker.speed_given - speed).abs() < 0.01 {
            return Ok(());
        }
        walker.speed_given = speed;
        self.set_graph_value(id, "speed", GraphValue::Number(f64::from(speed)), true)
    }

    /// Sends a walker somewhere again that slept or was saved.
    pub(super) fn walk_restore(&mut self, id: EntityId, goal: WalkGoal) {
        self.walk.set_goal(id, goal, false);
    }

    /// Begins a walk for a script. Returns whether it could.
    fn walk_send(
        &mut self,
        id: EntityId,
        to: GoalTo,
        options: WalkOptions,
        group: bool,
    ) -> Result<bool, String> {
        if self.walk.off() {
            return Ok(false);
        }
        self.walk.size_index(options.size.as_deref())?;
        if self.entities.get(id).is_none() {
            return Err(self.missing(id));
        }
        if !self.walk.walkers.contains_key(&id) || !self.thinks(id) {
            return Ok(false);
        }
        self.walk.set_goal(id, WalkGoal { to, options }, group);
        Ok(true)
    }

    /// The closest ground of a size of walker.
    fn ground_near(
        &self,
        point: Vec3,
        size: Option<&str>,
    ) -> Result<Option<(&NavMesh, navigation::NavPoint)>, String> {
        if self.walk.off() {
            return Ok(None);
        }
        let index = self.walk.size_index(size)?;
        Ok(self.walk.meshes().get(index).and_then(|mesh| {
            let found = mesh.nearest(point, mesh.default_extent(), &self.walk.filter)?;
            Some((mesh, found))
        }))
    }

    /// The number of a navigation size. Without a name, the first.
    pub(super) fn navigation_size(&self, name: Option<&str>) -> Result<usize, String> {
        self.walk.size_index(name)
    }

    /// The squares of large ground that the map of long ways keeps, and their bytes.
    pub fn navigation_map(&self) -> Option<(usize, usize)> {
        self.walk.routes.as_ref().map(Routes::kept)
    }

    /// The surfaces of each navigation size, as far as they are built.
    pub fn navigation_surfaces(&self) -> &[NavMesh] {
        self.walk.meshes()
    }

    /// The surfaces of one navigation size, their links, and the ways of the walkers on them.
    pub fn navigation_drawing(&self, size: usize) -> Option<NavDrawing> {
        let mesh = self.walk.meshes().get(size)?;
        let mut drawing = NavDrawing::default();
        for (_, area, corners) in mesh.polygons() {
            for pair in corners.windows(2).skip(1) {
                drawing
                    .triangles
                    .push(([corners[0], pair[0], pair[1]], area));
            }
        }
        for (&id, thing) in &self.walk.things {
            let Some(entity) = self.entities.get(id).filter(|_| thing.link) else {
                continue;
            };
            if let Some(line) = &entity.components.nav_link {
                let link = ground::link(line, entity.world(), &self.walk.areas);
                drawing
                    .links
                    .push((link.start, link.end, mesh.link_is_connected(id)));
            }
        }
        for (&id, walker) in &self.walk.walkers {
            let used = walker.params.as_ref().map_or(0, |params| params.surface);
            if used != size || walker.goal.is_none() {
                continue;
            }
            // The way it is going, which a new search would not always find again.
            let crowd = self.walk.crowd.as_ref();
            if let Some(way) = crowd.and_then(|crowd| crowd.way(id, self.walk.meshes())) {
                let points = way.iter().map(|point| point.position).collect();
                drawing.paths.push((id, points));
            }
        }
        Some(drawing)
    }
}

impl NavHost for World {
    fn walk_to(
        &mut self,
        entity: EntityId,
        target: WalkTarget,
        options: WalkOptions,
    ) -> Result<bool, String> {
        if let WalkTarget::Entity(other) = target
            && self.target_of(other).is_none()
        {
            return Err(self.missing(other));
        }
        self.walk_send(entity, GoalTo::Target(target), options, false)
    }

    fn follow(
        &mut self,
        entity: EntityId,
        other: EntityId,
        distance: f32,
        options: WalkOptions,
    ) -> Result<bool, String> {
        if entity == other {
            return Ok(false);
        }
        if self.target_of(other).is_none() {
            return Err(self.missing(other));
        }
        self.walk_send(entity, GoalTo::Follow(other, distance), options, false)
    }

    fn walk_group(
        &mut self,
        entities: &[EntityId],
        point: Vec3,
        options: WalkOptions,
    ) -> Result<bool, String> {
        let to = GoalTo::Target(WalkTarget::Point(point));
        let mut all = true;
        let mut sent = Vec::new();
        for &id in entities {
            if self.walk_send(id, to, options.clone(), true)? {
                sent.push(id);
            } else {
                all = false;
            }
        }
        // The crowd gives each its own place, so that they do not all press for one.
        for &id in &sent {
            self.walk_prepare(id);
        }
        let spread = match (&self.walk.surfaces, &mut self.walk.crowd) {
            (Surfaces::Ready(meshes, _), Some(crowd)) => crowd.move_group(&sent, point, meshes),
            _ => false,
        };
        for id in sent {
            if let Some(walker) = self.walk.walkers.get_mut(&id) {
                // Without places of their own each goes to the point itself.
                walker.group = spread;
                walker.sent = spread.then_some(point);
            }
        }
        Ok(all)
    }

    fn stop_walking(&mut self, entity: EntityId) -> Result<(), String> {
        if self.walk.off() || !self.walk.walkers.contains_key(&entity) {
            return Ok(());
        }
        self.walk.halt(entity);
        let Some(walker) = self.walk.walkers.get_mut(&entity) else {
            return Ok(());
        };
        walker.goal = None;
        walker.state = Walking::Idle;
        if std::mem::take(&mut walker.driving) {
            self.walk_stand(entity)?;
        }
        Ok(())
    }

    fn walking(&self, entity: EntityId) -> Walking {
        self.walk
            .walkers
            .get(&entity)
            .map_or(Walking::Idle, |walker| walker.state)
    }

    fn path_left(&self, entity: EntityId) -> f32 {
        let under_way = self
            .walk
            .walkers
            .get(&entity)
            .is_some_and(|walker| walker.goal.is_some() && walker.sent.is_some());
        let state = self.walk.crowd.as_ref().and_then(|c| c.state(entity));
        state.filter(|_| under_way).map_or(0.0, |s| s.remaining)
    }

    fn path(&self, from: Vec3, to: Vec3, size: Option<&str>) -> Result<NavPath, String> {
        let Some((mesh, _)) = self.ground_near(from, size)? else {
            return Ok(NavPath::default());
        };
        Ok(nav_path(mesh.find_path(from, to, &self.walk.filter)))
    }

    fn request_path(&mut self, from: Vec3, to: Vec3, size: Option<&str>) -> Result<u64, String> {
        let size = match self.walk.off() {
            true => None,
            false => Some(self.walk.size_index(size)?),
        };
        let filter = self.walk.filter.clone();
        let asked = &mut self.walk.asked;
        if asked.waiting.len() >= MOST_ASKED {
            return Err(format!("{MOST_ASKED} paths are being looked for already"));
        }
        asked.tickets += 1;
        let ticket = asked.tickets;
        match size {
            Some(size) => {
                let query = PathQuery::new(from, to, filter);
                asked.waiting.push_back((ticket, size, query));
            }
            None => asked.answer(ticket, NavPath::default()),
        }
        Ok(ticket)
    }

    fn take_path(&mut self, ticket: u64) -> Result<Option<NavPath>, String> {
        let asked = &mut self.walk.asked;
        if let Some(path) = asked.found.remove(&ticket) {
            return Ok(Some(path));
        }
        // They are looked for in the order of their numbers.
        let first = asked.waiting.front().map(|(first, ..)| *first);
        if first.is_some_and(|first| (first..=asked.tickets).contains(&ticket)) {
            return Ok(None);
        }
        Err("this path was fetched before, or was left lying for too long".to_owned())
    }

    fn nearest(&self, point: Vec3, reach: f32, size: Option<&str>) -> Result<Option<Vec3>, String> {
        if self.walk.off() {
            return Ok(None);
        }
        let index = self.walk.size_index(size)?;
        let found = self
            .walk
            .meshes()
            .get(index)
            .and_then(|mesh| mesh.nearest(point, Vec3::splat(reach), &self.walk.filter));
        Ok(found
            .map(|found| found.position)
            .filter(|found| found.distance(point) <= reach))
    }

    fn random_point(
        &self,
        around: Vec3,
        radius: f32,
        seed: u64,
        size: Option<&str>,
    ) -> Result<Option<Vec3>, String> {
        let Some((mesh, from)) = self.ground_near(around, size)? else {
            return Ok(None);
        };
        let mut rng = foundation::rng::Rng::from_seed(seed);
        let found = mesh.random_reachable_point(from, radius, &mut rng, &self.walk.filter);
        Ok(found.map(|found| found.position))
    }

    fn nav_raycast(
        &self,
        from: Vec3,
        to: Vec3,
        size: Option<&str>,
    ) -> Result<(bool, Vec3), String> {
        let Some((mesh, start)) = self.ground_near(from, size)? else {
            return Ok((true, from));
        };
        let (wall, end) = mesh.raycast(start, to, &self.walk.filter);
        Ok((wall.is_some(), end.position))
    }

    fn take_walk_events(&mut self) -> Vec<(EntityId, WalkEvent)> {
        std::mem::take(&mut self.walk.events)
    }
}
