//! Adapts the current playable level to the game bundle bridge.
//!
//! Converts a live [`PlayableLevel`] (with optional parent/child hierarchy and
//! transform metadata from [`SceneEditor`] or [`EntityMetadataOverride`]) into a
//! validated, deterministically ordered [`AdaptedGameBundle`] that maps field-for-field
//! into `game_bundle_bridge::GameBundleSpec`.
//!
//! This module only uses `std` and public workspace crate APIs so it can be
//! compiled standalone without `crate::` or `super::` imports.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use game_editor::SceneEditor;
use game_runtime::NavGrid;
use game_runtime::play::FIXED_DT;
use game_runtime::win32_game::InputState;
use live_link::level::{
    LevelBiome, LevelEntity, LevelEntityKind, PlayableLevel, SculptStamp, TerrainHeightfield,
};

#[allow(dead_code)]
pub const WORLD_SIZE_M: f32 = 96.0;
#[allow(dead_code)]
pub const WORLD_HALF_COORD: f64 = 46.0;
#[allow(dead_code)]
pub const MIN_WORLD_Y: f64 = -20.0;
#[allow(dead_code)]
pub const MAX_WORLD_Y: f64 = 40.0;

#[allow(dead_code)]
pub const DEFAULT_NAV_COLS: usize = 32;
#[allow(dead_code)]
pub const DEFAULT_NAV_ROWS: usize = 32;
#[allow(dead_code)]
pub const DEFAULT_NAV_CELL_M: f64 = 3.0;
#[allow(dead_code)]
pub const DEFAULT_SIM_TICKS: usize = 60;

#[allow(dead_code)]
pub const MAX_BUNDLE_NAME_LEN: usize = 64;
#[allow(dead_code)]
pub const MAX_ENTITY_NAME_LEN: usize = 64;
#[allow(dead_code)]
pub const MIN_ENTITIES: usize = 2;
#[allow(dead_code)]
pub const MAX_ENTITIES: usize = 128;
#[allow(dead_code)]
pub const MIN_SIM_TICKS: usize = 1;
#[allow(dead_code)]
pub const MAX_SIM_TICKS: usize = 600;
#[allow(dead_code)]
pub const MIN_FIXED_DT: f32 = 1.0 / 240.0;
#[allow(dead_code)]
pub const MAX_FIXED_DT: f32 = 0.1;
#[allow(dead_code)]
pub const MIN_NAV_DIM: usize = 4;
#[allow(dead_code)]
pub const MAX_NAV_DIM: usize = 64;
#[allow(dead_code)]
pub const MIN_NAV_CELL_M: f64 = 0.5;
#[allow(dead_code)]
pub const MAX_NAV_CELL_M: f64 = 24.0;
#[allow(dead_code)]
pub const MAX_SCULPT_STAMPS: usize = 64;
#[allow(dead_code)]
pub const MAX_MASS_KG: f64 = 1.0e7;
#[allow(dead_code)]
pub const MAX_SPEED_MPS: f32 = 100.0;
#[allow(dead_code)]
pub const MAX_SCALE_ABS: f64 = 64.0;

const SPAWN_POS_EPS: f32 = 1.0e-4;
const TRS_ROUNDTRIP_EPS: f64 = 1.0e-6;

/// Errors returned when adapting a [`PlayableLevel`] into an [`AdaptedGameBundle`].
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LevelBundleError {
    BundleName(String),
    Level(String),
    Entity(String),
    Hierarchy(String),
    Spawn(String),
    Terrain(String),
    NavConfig(String),
    SimulationConfig(String),
}

impl fmt::Display for LevelBundleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BundleName(msg) => write!(f, "invalid bundle name: {msg}"),
            Self::Level(msg) => write!(f, "invalid level: {msg}"),
            Self::Entity(msg) => write!(f, "invalid entity: {msg}"),
            Self::Hierarchy(msg) => write!(f, "invalid hierarchy: {msg}"),
            Self::Spawn(msg) => write!(f, "invalid player spawn: {msg}"),
            Self::Terrain(msg) => write!(f, "invalid terrain: {msg}"),
            Self::NavConfig(msg) => write!(f, "invalid navgrid config: {msg}"),
            Self::SimulationConfig(msg) => write!(f, "invalid simulation config: {msg}"),
        }
    }
}

impl std::error::Error for LevelBundleError {}

/// Optional per-entity hierarchy and physical metadata supplementing [`LevelEntity`].
#[allow(dead_code)]
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EntityMetadataOverride {
    pub parent_id: Option<u64>,
    pub rot_euler: Option<[f64; 3]>,
    pub scale: Option<[f64; 3]>,
    pub mass_kg: Option<f64>,
    pub restitution: Option<f64>,
}

/// Optional height/slope thresholds for deriving blocked nav cells from a level heightfield.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TerrainBlockingConfig {
    pub max_walkable_height: f32,
    pub min_walkable_normal_y: f32,
}

impl Default for TerrainBlockingConfig {
    fn default() -> Self {
        Self {
            max_walkable_height: 8.0,
            min_walkable_normal_y: 0.85,
        }
    }
}

/// Configuration for adapting a [`PlayableLevel`] into an [`AdaptedGameBundle`].
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq)]
pub struct LevelBundleOptions {
    pub bundle_name: String,
    pub nav_cols: usize,
    pub nav_rows: usize,
    pub nav_cell_m: f64,
    /// Explicitly blocked `(col, row)` cells in `NavGrid` coordinates.
    pub blocked_cells: Vec<(usize, usize)>,
    /// When `true`, also adds the nav cell occupied by each `Prop` entity to `blocked_cells`.
    /// Defaults to `false` so caller-supplied `blocked_cells` pass through unmodified.
    pub include_prop_cells: bool,
    /// When `Some`, derives additional blocked cells from `level.heightfield` using height and
    /// surface-normal thresholds. Currently fails closed in [`adapt_level_to_bundle`] because
    /// `game_bundle_bridge` does not preserve heightfields (see [`terrain_blocked_cells`]).
    pub terrain_blocking: Option<TerrainBlockingConfig>,
    pub nav_goal_xz: Option<[f64; 2]>,
    pub sim_ticks: usize,
    pub dt: f32,
    pub input_frames: Vec<InputState>,
    /// Optional per-entity hierarchy and physics overrides keyed by `LevelEntity::id`.
    pub entity_metadata: BTreeMap<u64, EntityMetadataOverride>,
}

#[allow(dead_code)]
impl LevelBundleOptions {
    pub fn new(bundle_name: impl Into<String>) -> Self {
        Self {
            bundle_name: bundle_name.into(),
            nav_cols: DEFAULT_NAV_COLS,
            nav_rows: DEFAULT_NAV_ROWS,
            nav_cell_m: DEFAULT_NAV_CELL_M,
            blocked_cells: Vec::new(),
            include_prop_cells: false,
            terrain_blocking: None,
            nav_goal_xz: None,
            sim_ticks: DEFAULT_SIM_TICKS,
            dt: FIXED_DT,
            input_frames: Vec::new(),
            entity_metadata: BTreeMap::new(),
        }
    }

    pub fn with_nav_grid(mut self, cols: usize, rows: usize, cell_m: f64) -> Self {
        self.nav_cols = cols;
        self.nav_rows = rows;
        self.nav_cell_m = cell_m;
        self
    }

    pub fn with_blocked_cells(mut self, cells: Vec<(usize, usize)>) -> Self {
        self.blocked_cells = cells;
        self
    }

    pub fn with_prop_cells(mut self, include: bool) -> Self {
        self.include_prop_cells = include;
        self
    }

    pub fn with_terrain_blocking(mut self, cfg: TerrainBlockingConfig) -> Self {
        self.terrain_blocking = Some(cfg);
        self
    }

    pub fn with_nav_goal(mut self, goal_xz: [f64; 2]) -> Self {
        self.nav_goal_xz = Some(goal_xz);
        self
    }

    pub fn with_sim(mut self, sim_ticks: usize, dt: f32) -> Self {
        self.sim_ticks = sim_ticks;
        self.dt = dt;
        self
    }

    pub fn with_input_frames(mut self, frames: Vec<InputState>) -> Self {
        self.input_frames = frames;
        self
    }

    pub fn with_parent_map(mut self, parents: BTreeMap<u64, Option<u64>>) -> Self {
        for (id, parent_id) in parents {
            self.entity_metadata.entry(id).or_default().parent_id = parent_id;
        }
        self
    }

    pub fn with_entity_metadata(mut self, metadata: BTreeMap<u64, EntityMetadataOverride>) -> Self {
        self.entity_metadata = metadata;
        self
    }
}

/// Deterministically ordered entity ready to map into `game_bundle_bridge::GameBundleEntitySpec`.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq)]
pub struct AdaptedBundleEntity {
    pub source_id: u64,
    pub name: String,
    pub kind: LevelEntityKind,
    pub parent_id: Option<u64>,
    /// Index of the parent entity inside [`AdaptedGameBundle::entities`].
    /// Always strictly less than this entity's own index.
    pub parent_index: Option<usize>,
    pub parent_name: Option<String>,
    /// Local position relative to `parent_index` (or world origin for roots).
    pub local_pos: [f64; 3],
    /// Resolved world position matching the source [`LevelEntity::pos`].
    pub world_pos: [f64; 3],
    pub rot_euler: [f64; 3],
    pub scale: [f64; 3],
    pub mass_kg: f64,
    pub restitution: f64,
    pub speed: f32,
}

/// Standalone bundle specification adapted from a [`PlayableLevel`].
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq)]
pub struct AdaptedGameBundle {
    pub bundle_name: String,
    pub biome: LevelBiome,
    pub terrain_world_size: f32,
    pub terrain_height_scale: f32,
    pub player_spawn: [f32; 3],
    pub heightfield: Option<TerrainHeightfield>,
    pub sculpt_stamps: Vec<SculptStamp>,
    pub entities: Vec<AdaptedBundleEntity>,
    pub nav_cols: usize,
    pub nav_rows: usize,
    pub nav_cell_m: f64,
    /// Validated, deduplicated, lexicographically sorted `(col, row)` blocked cells.
    pub blocked_cells: Vec<(usize, usize)>,
    pub nav_goal_xz: Option<[f64; 2]>,
    pub sim_ticks: usize,
    pub dt: f32,
    pub input_frames: Vec<InputState>,
}

#[allow(dead_code)]
impl AdaptedGameBundle {
    pub fn entity_by_id(&self, id: u64) -> Option<&AdaptedBundleEntity> {
        self.entities.iter().find(|e| e.source_id == id)
    }

    pub fn entity_by_name(&self, name: &str) -> Option<&AdaptedBundleEntity> {
        self.entities.iter().find(|e| e.name == name)
    }
}

/// Adapts a [`PlayableLevel`] into a validated, deterministically ordered [`AdaptedGameBundle`].
#[allow(dead_code)]
pub fn adapt_level_to_bundle(
    level: &PlayableLevel,
    options: &LevelBundleOptions,
) -> Result<AdaptedGameBundle, LevelBundleError> {
    validate_safe_name(&options.bundle_name, MAX_BUNDLE_NAME_LEN)
        .map_err(LevelBundleError::BundleName)?;
    level
        .validate()
        .map_err(|e| LevelBundleError::Level(e.to_string()))?;

    validate_sim_config(options)?;
    validate_nav_config(options)?;
    let sculpt_stamps = validate_and_canonicalize_stamps(&level.sculpt_stamps)?;
    if level.heightfield.is_some() {
        return Err(LevelBundleError::Terrain(
            "level heightfield terrain cannot be preserved by game_bundle_bridge (GameBundleSpec has no heightfield field)"
                .into(),
        ));
    }

    if !(MIN_ENTITIES..=MAX_ENTITIES).contains(&level.entities.len()) {
        return Err(LevelBundleError::Entity(format!(
            "entity count {} out of range {MIN_ENTITIES}..={MAX_ENTITIES}",
            level.entities.len()
        )));
    }

    let mut entity_by_id = BTreeMap::new();
    let mut seen_names = BTreeSet::new();
    let mut spawn_entity: Option<&LevelEntity> = None;

    for (idx, ent) in level.entities.iter().enumerate() {
        validate_safe_name(&ent.name, MAX_ENTITY_NAME_LEN).map_err(|msg| {
            LevelBundleError::Entity(format!("entity[{idx}] name invalid: {msg}"))
        })?;
        if !seen_names.insert(ent.name.as_str()) {
            return Err(LevelBundleError::Entity(format!(
                "duplicate entity name '{}'",
                ent.name
            )));
        }
        if entity_by_id.insert(ent.id, ent).is_some() {
            return Err(LevelBundleError::Entity(format!(
                "duplicate entity id {}",
                ent.id
            )));
        }
        let world_pos = [ent.pos[0] as f64, ent.pos[1] as f64, ent.pos[2] as f64];
        check_world_bounds(
            world_pos,
            &format!("entity '{}' (id={}) pos", ent.name, ent.id),
        )?;
        if !ent.yaw.is_finite() {
            return Err(LevelBundleError::Entity(format!(
                "entity '{}' (id={}) yaw is not finite",
                ent.name, ent.id
            )));
        }
        if !ent.speed.is_finite() || !(0.0..=MAX_SPEED_MPS).contains(&ent.speed) {
            return Err(LevelBundleError::Entity(format!(
                "entity '{}' (id={}) speed {} must be finite and in [0, {MAX_SPEED_MPS}]",
                ent.name, ent.id, ent.speed
            )));
        }
        if ent.kind == LevelEntityKind::PatrolDrone && ent.speed == 0.0 {
            return Err(LevelBundleError::Entity(format!(
                "entity '{}' (id={}) PatrolDrone speed must be > 0 (game_bundle_bridge drops 0.0 and export defaults to 4.2, while play.rs runs 3.5)",
                ent.name, ent.id
            )));
        }
        if ent.speed > 0.0 {
            let formatted = format!("{:.3}", ent.speed);
            if formatted.parse::<f32>().ok() != Some(ent.speed) {
                return Err(LevelBundleError::Entity(format!(
                    "entity '{}' (id={}) speed {} changes when rounded to 3 decimals by game_bundle_bridge ('{formatted}')",
                    ent.name, ent.id, ent.speed
                )));
            }
        }
        if ent.kind == LevelEntityKind::PlayerSpawn {
            if let Some(prev) = spawn_entity {
                return Err(LevelBundleError::Spawn(format!(
                    "level must contain exactly 1 PlayerSpawn entity, found '{}' (id={}) and '{}' (id={})",
                    prev.name, prev.id, ent.name, ent.id
                )));
            }
            spawn_entity = Some(ent);
        }
    }

    let spawn = spawn_entity.ok_or_else(|| {
        LevelBundleError::Spawn("level must contain exactly 1 PlayerSpawn entity, found 0".into())
    })?;
    let spawn_world = [
        canonicalize_f64(level.player_spawn[0] as f64),
        canonicalize_f64(level.player_spawn[1] as f64),
        canonicalize_f64(level.player_spawn[2] as f64),
    ];
    check_world_bounds(spawn_world, "player_spawn")?;
    for axis in 0..3 {
        if (spawn.pos[axis] - level.player_spawn[axis]).abs() > SPAWN_POS_EPS {
            return Err(LevelBundleError::Spawn(format!(
                "PlayerSpawn entity '{}' pos {:?} does not match level.player_spawn {:?}",
                spawn.name, spawn.pos, level.player_spawn
            )));
        }
    }

    // Validate entity_metadata keys and resolved parent/transform/physics parameters.
    for &meta_id in options.entity_metadata.keys() {
        if !entity_by_id.contains_key(&meta_id) {
            return Err(LevelBundleError::Hierarchy(format!(
                "entity_metadata references unknown entity id {meta_id}"
            )));
        }
    }

    struct PendingEntity<'a> {
        ent: &'a LevelEntity,
        parent_id: Option<u64>,
        world_pos: [f64; 3],
        rot_euler: [f64; 3],
        scale: [f64; 3],
        mass_kg: f64,
        restitution: f64,
        speed: f32,
    }

    let mut pending = BTreeMap::new();
    for (&id, &ent) in &entity_by_id {
        let (def_mass, def_restitution) = default_physics_for_kind(ent.kind);
        let meta = options.entity_metadata.get(&id);
        let parent_id = meta.and_then(|m| m.parent_id);
        if let Some(pid) = parent_id {
            if pid == id {
                return Err(LevelBundleError::Hierarchy(format!(
                    "entity '{}' (id={id}) cannot parent itself",
                    ent.name
                )));
            }
            if !entity_by_id.contains_key(&pid) {
                return Err(LevelBundleError::Hierarchy(format!(
                    "entity '{}' (id={id}) references unknown parent id {pid}",
                    ent.name
                )));
            }
        }

        let rot_euler = meta
            .and_then(|m| m.rot_euler)
            .unwrap_or([0.0, ent.yaw as f64, 0.0]);
        let scale = meta.and_then(|m| m.scale).unwrap_or([1.0; 3]);
        let mass_kg = meta.and_then(|m| m.mass_kg).unwrap_or(def_mass);
        let restitution = meta.and_then(|m| m.restitution).unwrap_or(def_restitution);

        check_finite_vec3(rot_euler, &format!("entity '{}' rot_euler", ent.name))?;
        check_finite_vec3(scale, &format!("entity '{}' scale", ent.name))?;
        if scale.iter().any(|&s| s <= 0.0 || s > MAX_SCALE_ABS) {
            return Err(LevelBundleError::Entity(format!(
                "entity '{}' (id={id}) scale {scale:?} must be in (0, {MAX_SCALE_ABS}]",
                ent.name
            )));
        }
        if !mass_kg.is_finite() || mass_kg <= 0.0 || mass_kg > MAX_MASS_KG {
            return Err(LevelBundleError::Entity(format!(
                "entity '{}' (id={id}) mass_kg {mass_kg} must be finite and in (0, {MAX_MASS_KG}]",
                ent.name
            )));
        }
        if !restitution.is_finite() || !(0.0..=1.0).contains(&restitution) {
            return Err(LevelBundleError::Entity(format!(
                "entity '{}' (id={id}) restitution {restitution} must be finite and in [0, 1]",
                ent.name
            )));
        }

        pending.insert(
            id,
            PendingEntity {
                ent,
                parent_id,
                world_pos: canonicalize_vec3([
                    ent.pos[0] as f64,
                    ent.pos[1] as f64,
                    ent.pos[2] as f64,
                ]),
                rot_euler: canonicalize_vec3(rot_euler),
                scale: canonicalize_vec3(scale),
                mass_kg: canonicalize_f64(mass_kg),
                restitution: canonicalize_f64(restitution),
                speed: canonicalize_f32(ent.speed),
            },
        );
    }

    // Build deterministic topological ordering via Kahn's algorithm ordered by (id, name).
    let mut children_by_parent: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    let mut ready = BTreeSet::new();
    for (&id, item) in &pending {
        match item.parent_id {
            Some(pid) => children_by_parent.entry(pid).or_default().push(id),
            None => {
                ready.insert((id, item.ent.name.clone()));
            }
        }
    }

    let mut ordered_ids = Vec::with_capacity(pending.len());
    while let Some((id, _name)) = ready.pop_first() {
        ordered_ids.push(id);
        if let Some(children) = children_by_parent.get(&id) {
            for &child_id in children {
                let child = &pending[&child_id];
                ready.insert((child_id, child.ent.name.clone()));
            }
        }
    }
    if ordered_ids.len() != pending.len() {
        return Err(LevelBundleError::Hierarchy(
            "hierarchy cycle detected in level entities".into(),
        ));
    }

    // Resolve parent_index and local_pos (inverting parent TRS chain top-down).
    let mut index_by_id: BTreeMap<u64, usize> = BTreeMap::new();
    let mut entities: Vec<AdaptedBundleEntity> = Vec::with_capacity(ordered_ids.len());

    for id in ordered_ids {
        let item = &pending[&id];
        let parent_index = item.parent_id.map(|pid| index_by_id[&pid]);
        let parent_name = item.parent_id.map(|pid| pending[&pid].ent.name.clone());

        let local_pos = if let Some(pid) = item.parent_id {
            // Collect ancestor indices from parent up to root, then invert top-down.
            let mut ancestors = Vec::new();
            let mut cur = Some(pid);
            while let Some(anc_id) = cur {
                let anc_idx = index_by_id[&anc_id];
                ancestors.push(anc_idx);
                cur = entities[anc_idx].parent_id;
            }
            ancestors.reverse();

            let mut p = item.world_pos;
            for &anc_idx in &ancestors {
                let anc = &entities[anc_idx];
                p = inverse_trs(p, anc.local_pos, anc.rot_euler, anc.scale);
            }
            let p = canonicalize_vec3(p);
            check_finite_vec3(p, &format!("entity '{}' computed local_pos", item.ent.name))?;

            // Verify forward TRS matches source world position.
            let mut check = p;
            for &anc_idx in ancestors.iter().rev() {
                let anc = &entities[anc_idx];
                check = apply_trs(check, anc.local_pos, anc.rot_euler, anc.scale);
            }
            if (check[0] - item.world_pos[0]).abs() > TRS_ROUNDTRIP_EPS
                || (check[1] - item.world_pos[1]).abs() > TRS_ROUNDTRIP_EPS
                || (check[2] - item.world_pos[2]).abs() > TRS_ROUNDTRIP_EPS
            {
                return Err(LevelBundleError::Hierarchy(format!(
                    "entity '{}' (id={id}) TRS roundtrip failed: expected {:?}, got {check:?}",
                    item.ent.name, item.world_pos
                )));
            }
            p
        } else {
            item.world_pos
        };

        let out_idx = entities.len();
        index_by_id.insert(id, out_idx);
        entities.push(AdaptedBundleEntity {
            source_id: id,
            name: item.ent.name.clone(),
            kind: item.ent.kind,
            parent_id: item.parent_id,
            parent_index,
            parent_name,
            local_pos,
            world_pos: item.world_pos,
            rot_euler: item.rot_euler,
            scale: item.scale,
            mass_kg: item.mass_kg,
            restitution: item.restitution,
            speed: item.speed,
        });
    }

    // Validate, deduplicate, and canonically sort blocked cells.
    let mut blocked_set: BTreeSet<(usize, usize)> =
        canonical_blocked_cells(&options.blocked_cells, options.nav_cols, options.nav_rows)?
            .into_iter()
            .collect();

    let nav = NavGrid::new(options.nav_cols, options.nav_rows, options.nav_cell_m);
    let half_x = (options.nav_cols as f64 * options.nav_cell_m) * 0.5;
    let half_z = (options.nav_rows as f64 * options.nav_cell_m) * 0.5;
    let to_nav_xz = |xz: [f64; 2]| [xz[0] + half_x, xz[1] + half_z];

    if options.include_prop_cells {
        for ent in &entities {
            if ent.kind == LevelEntityKind::Prop {
                let cell = nav
                    .world_to_cell(to_nav_xz([ent.world_pos[0], ent.world_pos[2]]))
                    .ok_or_else(|| {
                        LevelBundleError::NavConfig(format!(
                            "prop '{}' position {:?} falls outside navgrid bounds",
                            ent.name, ent.world_pos
                        ))
                    })?;
                blocked_set.insert(cell);
            }
        }
    }

    if let Some(cfg) = options.terrain_blocking {
        let Some(ref hf) = level.heightfield else {
            return Err(LevelBundleError::Terrain(
                "terrain_blocking requested but level has no heightfield".into(),
            ));
        };
        for cell in terrain_blocked_cells(
            hf,
            level.terrain_world_size,
            options.nav_cols,
            options.nav_rows,
            options.nav_cell_m,
            cfg,
        )? {
            blocked_set.insert(cell);
        }
    }

    // Validate spawn and goal map onto the nav grid.
    let spawn_ent = entities
        .iter()
        .find(|e| e.kind == LevelEntityKind::PlayerSpawn)
        .ok_or_else(|| LevelBundleError::Spawn("missing PlayerSpawn in adapted entities".into()))?;
    if nav
        .world_to_cell(to_nav_xz([spawn_ent.world_pos[0], spawn_ent.world_pos[2]]))
        .is_none()
    {
        return Err(LevelBundleError::NavConfig(format!(
            "player spawn {:?} falls outside {}x{} navgrid (cell_m={})",
            spawn_ent.world_pos, options.nav_cols, options.nav_rows, options.nav_cell_m
        )));
    }

    let nav_goal_xz = if let Some(goal) = options.nav_goal_xz {
        let goal = [canonicalize_f64(goal[0]), canonicalize_f64(goal[1])];
        if nav.world_to_cell(to_nav_xz(goal)).is_none() {
            return Err(LevelBundleError::NavConfig(format!(
                "nav_goal_xz {goal:?} falls outside {}x{} navgrid (cell_m={})",
                options.nav_cols, options.nav_rows, options.nav_cell_m
            )));
        }
        Some(goal)
    } else {
        let default_goal_ent = entities
            .iter()
            .find(|e| e.kind == LevelEntityKind::Crystal)
            .or_else(|| {
                entities.iter().find(|e| {
                    e.kind != LevelEntityKind::PlayerSpawn && e.kind != LevelEntityKind::Prop
                })
            });
        let Some(goal_ent) = default_goal_ent else {
            return Err(LevelBundleError::NavConfig(
                "no crystal/non-prop goal entity and nav_goal_xz is None".into(),
            ));
        };
        if nav
            .world_to_cell(to_nav_xz([goal_ent.world_pos[0], goal_ent.world_pos[2]]))
            .is_none()
        {
            return Err(LevelBundleError::NavConfig(format!(
                "default nav goal entity '{}' position {:?} falls outside navgrid bounds",
                goal_ent.name, goal_ent.world_pos
            )));
        }
        None
    };

    Ok(AdaptedGameBundle {
        bundle_name: options.bundle_name.clone(),
        biome: level.biome,
        terrain_world_size: canonicalize_f32(level.terrain_world_size),
        terrain_height_scale: canonicalize_f32(level.terrain_height_scale),
        player_spawn: [
            canonicalize_f32(level.player_spawn[0]),
            canonicalize_f32(level.player_spawn[1]),
            canonicalize_f32(level.player_spawn[2]),
        ],
        heightfield: None,
        sculpt_stamps,
        entities,
        nav_cols: options.nav_cols,
        nav_rows: options.nav_rows,
        nav_cell_m: canonicalize_f64(options.nav_cell_m),
        blocked_cells: blocked_set.into_iter().collect(),
        nav_goal_xz,
        sim_ticks: options.sim_ticks,
        dt: canonicalize_f32(options.dt),
        input_frames: options.input_frames.clone(),
    })
}

/// Adapts a [`PlayableLevel`] using hierarchy, rotation, scale, mass, and restitution metadata
/// drawn from its companion [`SceneEditor`]. Every entity in `level.entities` must exist in
/// `editor.nodes`.
#[allow(dead_code)]
pub fn adapt_level_and_editor(
    level: &PlayableLevel,
    editor: &SceneEditor,
    options: &LevelBundleOptions,
) -> Result<AdaptedGameBundle, LevelBundleError> {
    editor
        .validate_hierarchy()
        .map_err(LevelBundleError::Hierarchy)?;

    let mut metadata = options.entity_metadata.clone();
    for ent in &level.entities {
        let node = editor.nodes.get(&ent.id).ok_or_else(|| {
            LevelBundleError::Hierarchy(format!(
                "level entity '{}' (id={}) not found in SceneEditor",
                ent.name, ent.id
            ))
        })?;
        let entry = metadata.entry(ent.id).or_default();
        if entry.parent_id.is_none() {
            entry.parent_id = node.parent;
        }
        if entry.rot_euler.is_none() {
            entry.rot_euler = Some(node.rot_euler);
        }
        if entry.scale.is_none() {
            entry.scale = Some(node.scale);
        }
        if entry.mass_kg.is_none() {
            entry.mass_kg = Some(node.mass_kg);
        }
        if entry.restitution.is_none() {
            entry.restitution = Some(node.restitution);
        }
    }

    let mut merged = options.clone();
    merged.entity_metadata = metadata;
    adapt_level_to_bundle(level, &merged)
}

/// Validates, deduplicates, and lexicographically sorts `(col, row)` blocked nav cells.
#[allow(dead_code)]
pub fn canonical_blocked_cells(
    blocked_cells: &[(usize, usize)],
    nav_cols: usize,
    nav_rows: usize,
) -> Result<Vec<(usize, usize)>, LevelBundleError> {
    if !(MIN_NAV_DIM..=MAX_NAV_DIM).contains(&nav_cols)
        || !(MIN_NAV_DIM..=MAX_NAV_DIM).contains(&nav_rows)
    {
        return Err(LevelBundleError::NavConfig(format!(
            "nav dimensions {nav_cols}x{nav_rows} out of range {MIN_NAV_DIM}..={MAX_NAV_DIM}"
        )));
    }
    let max_cells = nav_cols
        .checked_mul(nav_rows)
        .ok_or_else(|| LevelBundleError::NavConfig("nav cell count overflow".into()))?;
    if blocked_cells.len() > max_cells {
        return Err(LevelBundleError::NavConfig(format!(
            "blocked_cells count {} exceeds grid capacity {max_cells}",
            blocked_cells.len()
        )));
    }
    let mut set = BTreeSet::new();
    for &(c, r) in blocked_cells {
        if c >= nav_cols || r >= nav_rows {
            return Err(LevelBundleError::NavConfig(format!(
                "blocked cell ({c}, {r}) outside {nav_cols}x{nav_rows} grid"
            )));
        }
        set.insert((c, r));
    }
    Ok(set.into_iter().collect())
}

/// Computes blocked nav cells from a [`TerrainHeightfield`] based on max walkable height and
/// minimum walkable surface normal Y component.
#[allow(dead_code)]
pub fn terrain_blocked_cells(
    heightfield: &TerrainHeightfield,
    world_size: f32,
    nav_cols: usize,
    nav_rows: usize,
    nav_cell_m: f64,
    cfg: TerrainBlockingConfig,
) -> Result<Vec<(usize, usize)>, LevelBundleError> {
    if heightfield.ncols < 2
        || heightfield.nrows < 2
        || heightfield.ncols > 257
        || heightfield.nrows > 257
        || heightfield.heights.len() != heightfield.ncols * heightfield.nrows
    {
        return Err(LevelBundleError::Terrain(format!(
            "invalid heightfield dimensions {}x{} with {} samples",
            heightfield.ncols,
            heightfield.nrows,
            heightfield.heights.len()
        )));
    }
    if heightfield.heights.iter().any(|h| !h.is_finite()) {
        return Err(LevelBundleError::Terrain(
            "heightfield contains non-finite sample".into(),
        ));
    }
    if !world_size.is_finite() || world_size <= 0.0 {
        return Err(LevelBundleError::Terrain(format!(
            "terrain world_size {world_size} must be finite and > 0"
        )));
    }
    if !(MIN_NAV_DIM..=MAX_NAV_DIM).contains(&nav_cols)
        || !(MIN_NAV_DIM..=MAX_NAV_DIM).contains(&nav_rows)
    {
        return Err(LevelBundleError::NavConfig(format!(
            "nav dimensions {nav_cols}x{nav_rows} out of range {MIN_NAV_DIM}..={MAX_NAV_DIM}"
        )));
    }
    if !nav_cell_m.is_finite() || !(MIN_NAV_CELL_M..=MAX_NAV_CELL_M).contains(&nav_cell_m) {
        return Err(LevelBundleError::NavConfig(format!(
            "nav_cell_m {nav_cell_m} must be finite and in {MIN_NAV_CELL_M}..={MAX_NAV_CELL_M}"
        )));
    }
    if !cfg.max_walkable_height.is_finite() {
        return Err(LevelBundleError::Terrain(
            "max_walkable_height must be finite".into(),
        ));
    }
    if !cfg.min_walkable_normal_y.is_finite() || !(0.0..=1.0).contains(&cfg.min_walkable_normal_y) {
        return Err(LevelBundleError::Terrain(format!(
            "min_walkable_normal_y {} must be finite and in [0, 1]",
            cfg.min_walkable_normal_y
        )));
    }

    let half_x = (nav_cols as f64 * nav_cell_m) * 0.5;
    let half_z = (nav_rows as f64 * nav_cell_m) * 0.5;
    let world_size_f64 = f64::from(world_size);
    let eps = (nav_cell_m * 0.25).max(1.0e-3);
    let sample_at = |wx: f64, wz: f64| -> f32 {
        let nx = ((wx / world_size_f64) + 0.5).clamp(0.0, 1.0) as f32;
        let nz = ((wz / world_size_f64) + 0.5).clamp(0.0, 1.0) as f32;
        heightfield.sample_bilinear(nx, nz)
    };

    let mut blocked = Vec::new();
    for r in 0..nav_rows {
        let wz = -half_z + (r as f64 + 0.5) * nav_cell_m;
        for c in 0..nav_cols {
            let wx = -half_x + (c as f64 + 0.5) * nav_cell_m;
            let h = sample_at(wx, wz);
            let h_l = f64::from(sample_at(wx - eps, wz));
            let h_r = f64::from(sample_at(wx + eps, wz));
            let h_d = f64::from(sample_at(wx, wz - eps));
            let h_u = f64::from(sample_at(wx, wz + eps));
            let dh_dx = (h_r - h_l) / (2.0 * eps);
            let dh_dz = (h_u - h_d) / (2.0 * eps);
            let ny = 1.0 / (dh_dx * dh_dx + dh_dz * dh_dz + 1.0).sqrt();
            if h > cfg.max_walkable_height || (ny as f32) < cfg.min_walkable_normal_y {
                blocked.push((c, r));
            }
        }
    }
    Ok(blocked)
}

fn default_physics_for_kind(kind: LevelEntityKind) -> (f64, f64) {
    match kind {
        LevelEntityKind::PlayerSpawn => (75.0, 0.1),
        LevelEntityKind::Crystal => (5.0, 0.3),
        LevelEntityKind::PatrolDrone => (25.0, 0.2),
        LevelEntityKind::Prop => (1000.0, 0.15),
    }
}

fn validate_nav_config(options: &LevelBundleOptions) -> Result<(), LevelBundleError> {
    if !(MIN_NAV_DIM..=MAX_NAV_DIM).contains(&options.nav_cols)
        || !(MIN_NAV_DIM..=MAX_NAV_DIM).contains(&options.nav_rows)
    {
        return Err(LevelBundleError::NavConfig(format!(
            "nav dimensions {}x{} out of range {MIN_NAV_DIM}..={MAX_NAV_DIM}",
            options.nav_cols, options.nav_rows
        )));
    }
    if !options.nav_cell_m.is_finite()
        || !(MIN_NAV_CELL_M..=MAX_NAV_CELL_M).contains(&options.nav_cell_m)
    {
        return Err(LevelBundleError::NavConfig(format!(
            "nav_cell_m {} must be finite and in {MIN_NAV_CELL_M}..={MAX_NAV_CELL_M}",
            options.nav_cell_m
        )));
    }
    if let Some(goal) = options.nav_goal_xz
        && (!goal[0].is_finite()
            || !goal[1].is_finite()
            || goal[0].abs() > WORLD_HALF_COORD
            || goal[1].abs() > WORLD_HALF_COORD)
    {
        return Err(LevelBundleError::NavConfig(format!(
            "nav_goal_xz {goal:?} must be finite and within [-{WORLD_HALF_COORD}, {WORLD_HALF_COORD}]"
        )));
    }
    Ok(())
}

fn validate_sim_config(options: &LevelBundleOptions) -> Result<(), LevelBundleError> {
    if !(MIN_SIM_TICKS..=MAX_SIM_TICKS).contains(&options.sim_ticks) {
        return Err(LevelBundleError::SimulationConfig(format!(
            "sim_ticks {} out of range {MIN_SIM_TICKS}..={MAX_SIM_TICKS}",
            options.sim_ticks
        )));
    }
    if !options.dt.is_finite() || !(MIN_FIXED_DT..=MAX_FIXED_DT).contains(&options.dt) {
        return Err(LevelBundleError::SimulationConfig(format!(
            "dt {} must be finite and in [{MIN_FIXED_DT}, {MAX_FIXED_DT}]",
            options.dt
        )));
    }
    if !options.input_frames.is_empty() {
        if options.input_frames.len() != options.sim_ticks {
            return Err(LevelBundleError::SimulationConfig(format!(
                "input_frames len {} must equal sim_ticks {}",
                options.input_frames.len(),
                options.sim_ticks
            )));
        }
        for (i, frame) in options.input_frames.iter().enumerate() {
            if !frame.mouse_dx.is_finite() || !frame.mouse_dy.is_finite() {
                return Err(LevelBundleError::SimulationConfig(format!(
                    "input_frames[{i}] contains non-finite mouse delta"
                )));
            }
        }
    }
    Ok(())
}

fn validate_and_canonicalize_stamps(
    stamps: &[SculptStamp],
) -> Result<Vec<SculptStamp>, LevelBundleError> {
    if stamps.len() > MAX_SCULPT_STAMPS {
        return Err(LevelBundleError::Terrain(format!(
            "sculpt_stamps count {} exceeds {MAX_SCULPT_STAMPS}",
            stamps.len()
        )));
    }
    let mut out = Vec::with_capacity(stamps.len());
    for (idx, st) in stamps.iter().enumerate() {
        let center_f64 = [
            st.center[0] as f64,
            st.center[1] as f64,
            st.center[2] as f64,
        ];
        check_world_bounds(center_f64, &format!("sculpt_stamp[{idx}].center"))?;
        if !st.radius.is_finite() || st.radius <= 0.0 || st.radius > WORLD_SIZE_M {
            return Err(LevelBundleError::Terrain(format!(
                "sculpt_stamp[{idx}].radius {} must be finite and in (0, {WORLD_SIZE_M}]",
                st.radius
            )));
        }
        if !st.delta_y.is_finite() || st.delta_y.abs() > WORLD_SIZE_M {
            return Err(LevelBundleError::Terrain(format!(
                "sculpt_stamp[{idx}].delta_y {} must be finite and within [-{WORLD_SIZE_M}, {WORLD_SIZE_M}]",
                st.delta_y
            )));
        }
        out.push(SculptStamp {
            center: [
                canonicalize_f32(st.center[0]),
                canonicalize_f32(st.center[1]),
                canonicalize_f32(st.center[2]),
            ],
            radius: canonicalize_f32(st.radius),
            delta_y: canonicalize_f32(st.delta_y),
        });
    }
    Ok(out)
}

fn validate_safe_name(name: &str, max_len: usize) -> Result<(), String> {
    if name.is_empty() || name.len() > max_len {
        return Err(format!("length {} must be in 1..={max_len}", name.len()));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(format!(
            "'{name}' must contain only ASCII letters, digits, '_' or '-'"
        ));
    }
    let upper = name.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        return Err(format!("'{name}' is a reserved device name"));
    }
    Ok(())
}

fn check_finite_vec3(v: [f64; 3], field: &str) -> Result<(), LevelBundleError> {
    if v.iter().all(|c| c.is_finite()) {
        Ok(())
    } else {
        Err(LevelBundleError::Entity(format!(
            "non-finite float in {field}: {v:?}"
        )))
    }
}

fn check_world_bounds(v: [f64; 3], field: &str) -> Result<(), LevelBundleError> {
    check_finite_vec3(v, field)?;
    if v[0].abs() > WORLD_HALF_COORD
        || v[2].abs() > WORLD_HALF_COORD
        || !(MIN_WORLD_Y..=MAX_WORLD_Y).contains(&v[1])
    {
        return Err(LevelBundleError::Entity(format!(
            "{field} {v:?} outside world bounds (x,z in [-{WORLD_HALF_COORD}, {WORLD_HALF_COORD}], y in [{MIN_WORLD_Y}, {MAX_WORLD_Y}])"
        )));
    }
    Ok(())
}

/// Forward TRS matching `game_editor::SceneEditor::world_position` (`T * Rz * Ry * Rx * S`).
fn apply_trs(point: [f64; 3], pos: [f64; 3], rot_euler: [f64; 3], scale: [f64; 3]) -> [f64; 3] {
    let sx_p = point[0] * scale[0];
    let sy_p = point[1] * scale[1];
    let sz_p = point[2] * scale[2];

    let (sx, cx) = rot_euler[0].sin_cos();
    let (sy, cy) = rot_euler[1].sin_cos();
    let (sz, cz) = rot_euler[2].sin_cos();

    let x1 = sx_p;
    let y1 = cx * sy_p - sx * sz_p;
    let z1 = sx * sy_p + cx * sz_p;

    let x2 = cy * x1 + sy * z1;
    let y2 = y1;
    let z2 = -sy * x1 + cy * z1;

    let x3 = cz * x2 - sz * y2;
    let y3 = sz * x2 + cz * y2;
    let z3 = z2;

    [x3 + pos[0], y3 + pos[1], z3 + pos[2]]
}

/// Inverse of [`apply_trs`]: undoes translation, Rz, Ry, Rx, and scale.
fn inverse_trs(world: [f64; 3], pos: [f64; 3], rot_euler: [f64; 3], scale: [f64; 3]) -> [f64; 3] {
    let x3 = world[0] - pos[0];
    let y3 = world[1] - pos[1];
    let z3 = world[2] - pos[2];

    let (sx, cx) = rot_euler[0].sin_cos();
    let (sy, cy) = rot_euler[1].sin_cos();
    let (sz, cz) = rot_euler[2].sin_cos();

    let x2 = cz * x3 + sz * y3;
    let y2 = -sz * x3 + cz * y3;
    let z2 = z3;

    let x1 = cy * x2 - sy * z2;
    let y1 = y2;
    let z1 = sy * x2 + cy * z2;

    let sx_p = x1;
    let sy_p = cx * y1 + sx * z1;
    let sz_p = -sx * y1 + cx * z1;

    [sx_p / scale[0], sy_p / scale[1], sz_p / scale[2]]
}

fn canonicalize_f64(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

fn canonicalize_f32(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

fn canonicalize_vec3(v: [f64; 3]) -> [f64; 3] {
    [
        canonicalize_f64(v[0]),
        canonicalize_f64(v[1]),
        canonicalize_f64(v[2]),
    ]
}

/// Converts an [`AdaptedGameBundle`] into a `GameBundleSpec` using caller-supplied paths for
/// `GameBundleSpec` and `GameBundleEntitySpec`, avoiding `crate::` or `super::` imports inside
/// this standalone adapter module.
#[allow(unused_macros)]
macro_rules! game_bundle_spec {
    ($adapted:expr, $spec_ty:path, $entity_ty:path) => {{
        type Spec = $spec_ty;
        type Entity = $entity_ty;
        let adapted = &$adapted;
        Spec {
            bundle_name: adapted.bundle_name.clone(),
            biome: adapted.biome,
            entities: adapted
                .entities
                .iter()
                .map(|e| Entity {
                    name: e.name.clone(),
                    kind: e.kind,
                    parent_index: e.parent_index,
                    local_pos: e.local_pos,
                    rot_euler: e.rot_euler,
                    scale: e.scale,
                    mass_kg: e.mass_kg,
                    restitution: e.restitution,
                    speed: e.speed,
                })
                .collect(),
            sculpt_stamps: adapted.sculpt_stamps.clone(),
            nav_cols: adapted.nav_cols,
            nav_rows: adapted.nav_rows,
            nav_cell_m: adapted.nav_cell_m,
            blocked_cells: adapted.blocked_cells.clone(),
            nav_goal_xz: adapted.nav_goal_xz,
            sim_ticks: adapted.sim_ticks,
            dt: adapted.dt,
            input_frames: adapted.input_frames.clone(),
        }
    }};
}

#[allow(unused_imports)]
pub(crate) use game_bundle_spec;
