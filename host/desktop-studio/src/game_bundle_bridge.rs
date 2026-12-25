//! Game Studio Level & Runtime Bundle Bridge (IW6-D).
//!
//! Authors a hierarchical multi-entity level in [`game_editor::SceneEditor`], validates and
//! resolves world-space transforms, compiles the level into a portable `BSLEVEL 1` asset and
//! [`game_runtime::GameRuntime`] (`BSWGAME1`) snapshot with [`game_runtime::NavGrid`] pathfinding
//! verification, executes a deterministic [`game_runtime::InputTape`] fixed-timestep simulation
//! twice on fresh [`game_runtime::play::PlayableGame`] instances to prove bit-exact replay via
//! [`game_runtime::playable_game_checksum`], verifies [`game_runtime::FullStateDelta`] binary
//! replication roundtrip, writes portable JSON/binary artifacts to disk, and registers every
//! artifact in [`asset_db::AssetDb`] with DAG dependency edges and SHA-256 provenance.

use foundation::path::Canonical as _;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

use agent_api::{JsonValue, to_json_pretty};
use asset_db::{AssetDb, AssetId, AssetKind, ProvenanceRecord, fnv1a_64, sha256_hex};
use game_editor::SceneEditor;
use game_runtime::play::{FIXED_DT, PlayableGame};
use game_runtime::win32_game::InputState;
use game_runtime::{
    FullStateDelta, GameRuntime, InputTape, NavGrid, playable_game_checksum,
};
use live_link::level::{LevelBiome, LevelEntityKind, PlayableLevel, SculptStamp};

use crate::bridge_support;

/// Canonical schema identifier for `bundle_manifest.json`.
pub const BUNDLE_MANIFEST_SCHEMA: &str = "forge.game_bundle.manifest.v1";
/// Canonical schema identifier for `replay_report.json`.
pub const REPLAY_REPORT_SCHEMA: &str = "forge.game_bundle.replay_report.v1";
/// Provenance tool name recorded in `AssetDb`.
pub const BRIDGE_TOOL_NAME: &str = "desktop-studio.game_bundle_bridge";
/// Provenance tool version recorded in `AssetDb`.
pub const BRIDGE_TOOL_VERSION: &str = "1.0.0";

/// Standard playable field size (meters), matching `game_runtime::play`.
pub const WORLD_SIZE_M: f32 = 96.0;
/// Maximum allowed `|x|` and `|z|` world coordinate (leaves a 2 m border margin inside 96 m).
pub const WORLD_HALF_COORD: f64 = 46.0;
/// Minimum allowed world Y coordinate (meters).
pub const MIN_WORLD_Y: f64 = -20.0;
/// Maximum allowed world Y coordinate (meters).
pub const MAX_WORLD_Y: f64 = 40.0;

pub const MAX_BUNDLE_NAME_LEN: usize = 64;
pub const MAX_ENTITY_NAME_LEN: usize = 64;
pub const MIN_ENTITIES: usize = 2;
pub const MAX_ENTITIES: usize = 128;
pub const MIN_SIM_TICKS: usize = 1;
pub const MAX_SIM_TICKS: usize = 600;
pub const MIN_FIXED_DT: f32 = 1.0 / 240.0;
pub const MAX_FIXED_DT: f32 = 0.1;
pub const MIN_NAV_DIM: usize = 4;
pub const MAX_NAV_DIM: usize = 64;
pub const MIN_NAV_CELL_M: f64 = 0.5;
pub const MAX_NAV_CELL_M: f64 = 24.0;
pub const MAX_SCULPT_STAMPS: usize = 64;
pub const MAX_MASS_KG: f64 = 1.0e7;
pub const MAX_SPEED_MPS: f32 = 100.0;
pub const MAX_SCALE_ABS: f64 = 64.0;

pub(crate) const LEVEL_FILE: &str = "level.bslevel";
const RUNTIME_FILE: &str = "runtime.bswgame";
const TAPE_FILE: &str = "input_tape.bswtape";
const REPLAY_REPORT_FILE: &str = "replay_report.json";
const MANIFEST_FILE: &str = "bundle_manifest.json";

/// Errors returned by [`run_game_bundle_bridge`] and [`GameBundleSpec::validate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GameBundleError {
    InvalidBundleName(String),
    InvalidPath(String),
    InvalidEntity(String),
    InvalidHierarchy(String),
    InvalidSimulationConfig(String),
    InvalidNavConfig(String),
    LevelFormat(String),
    NavUnreachable {
        start_cell: (usize, usize),
        goal_cell: (usize, usize),
    },
    ReplayMismatch {
        run_a: u64,
        run_b: u64,
    },
    RuntimeVerification(String),
    Io(String),
    AssetDb(String),
    Serialization(String),
}

impl fmt::Display for GameBundleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBundleName(msg) => write!(f, "invalid bundle name: {msg}"),
            Self::InvalidPath(msg) => write!(f, "invalid output path: {msg}"),
            Self::InvalidEntity(msg) => write!(f, "invalid entity specification: {msg}"),
            Self::InvalidHierarchy(msg) => write!(f, "invalid scene hierarchy: {msg}"),
            Self::InvalidSimulationConfig(msg) => write!(f, "invalid simulation config: {msg}"),
            Self::InvalidNavConfig(msg) => write!(f, "invalid navgrid config: {msg}"),
            Self::LevelFormat(msg) => write!(f, "level format error: {msg}"),
            Self::NavUnreachable {
                start_cell,
                goal_cell,
            } => write!(
                f,
                "navgrid goal cell {goal_cell:?} is unreachable from start cell {start_cell:?}"
            ),
            Self::ReplayMismatch { run_a, run_b } => write!(
                f,
                "non-deterministic replay checksum mismatch: run_a={run_a:016x}, run_b={run_b:016x}"
            ),
            Self::RuntimeVerification(msg) => write!(f, "runtime verification failed: {msg}"),
            Self::Io(msg) => write!(f, "bundle I/O error: {msg}"),
            Self::AssetDb(msg) => write!(f, "asset database error: {msg}"),
            Self::Serialization(msg) => write!(f, "serialization error: {msg}"),
        }
    }
}

impl std::error::Error for GameBundleError {}

/// Authored entity entry passed into [`GameBundleSpec`].
#[derive(Debug, Clone, PartialEq)]
pub struct GameBundleEntitySpec {
    pub name: String,
    pub kind: LevelEntityKind,
    /// Optional index of the parent entity inside [`GameBundleSpec::entities`].
    pub parent_index: Option<usize>,
    /// Local translation `[x, y, z]` relative to `parent_index` (or world origin).
    pub local_pos: [f64; 3],
    /// Local Euler rotation `[rx, ry, rz]` in radians (XYZ order matching `game_editor`).
    pub rot_euler: [f64; 3],
    /// Local scale `[sx, sy, sz]` (each component must be finite and strictly positive).
    pub scale: [f64; 3],
    pub mass_kg: f64,
    pub restitution: f64,
    pub speed: f32,
}

impl GameBundleEntitySpec {
    /// Creates an entity with identity rotation/scale and sensible physical defaults.
    pub fn new(name: impl Into<String>, kind: LevelEntityKind, local_pos: [f64; 3]) -> Self {
        let (mass_kg, restitution, speed) = match kind {
            LevelEntityKind::PlayerSpawn => (75.0, 0.1, 0.0),
            LevelEntityKind::Crystal => (5.0, 0.3, 0.0),
            LevelEntityKind::PatrolDrone => (25.0, 0.2, 4.2),
            LevelEntityKind::Prop => (1000.0, 0.15, 0.0),
        };
        Self {
            name: name.into(),
            kind,
            parent_index: None,
            local_pos,
            rot_euler: [0.0; 3],
            scale: [1.0; 3],
            mass_kg,
            restitution,
            speed,
        }
    }
}

/// Complete specification for building and verifying a portable game runtime bundle.
#[derive(Debug, Clone, PartialEq)]
pub struct GameBundleSpec {
    pub bundle_name: String,
    pub biome: LevelBiome,
    /// Authored dimensions stored in `level.bslevel`. The runtime always plays the
    /// fixed [`WORLD_SIZE_M`] field, so neither value changes the simulation.
    pub terrain_world_size: f32,
    pub terrain_height_scale: f32,
    /// Entities authored into `game_editor::SceneEditor`. Must include exactly one
    /// [`LevelEntityKind::PlayerSpawn`] and at least one other entity.
    pub entities: Vec<GameBundleEntitySpec>,
    pub sculpt_stamps: Vec<SculptStamp>,
    pub nav_cols: usize,
    pub nav_rows: usize,
    pub nav_cell_m: f64,
    /// Explicitly blocked `(col, row)` cells in `NavGrid` coordinates.
    pub blocked_cells: Vec<(usize, usize)>,
    /// Optional target `[x, z]` in centered world space (`[-46, 46]`). When `None`, the
    /// bridge targets the first `Crystal` (or first non-spawn, non-prop entity).
    pub nav_goal_xz: Option<[f64; 2]>,
    pub sim_ticks: usize,
    pub dt: f32,
    /// Explicit per-tick input frames. When empty, a deterministic multi-phase input
    /// sequence of length `sim_ticks` is synthesized. When non-empty, its length must
    /// equal `sim_ticks` and every float must be finite.
    pub input_frames: Vec<InputState>,
}

impl GameBundleSpec {
    /// Returns a valid multi-entity hierarchical arena preset aligned to the 96 m field.
    pub fn default_arena(bundle_name: impl Into<String>) -> Self {
        let mut root = GameBundleEntitySpec::new("arena_root", LevelEntityKind::Prop, [0.0, 0.0, 0.0]);
        root.rot_euler = [0.0, 0.0, 0.0];
        root.mass_kg = 10_000.0;

        let mut spawn = GameBundleEntitySpec::new(
            "player_spawn",
            LevelEntityKind::PlayerSpawn,
            [-12.0, 0.0, 12.0],
        );
        spawn.parent_index = Some(0);

        let mut crystal_a = GameBundleEntitySpec::new(
            "crystal_alpha",
            LevelEntityKind::Crystal,
            [9.0, 1.0, -9.0],
        );
        crystal_a.parent_index = Some(0);

        let mut crystal_b = GameBundleEntitySpec::new(
            "crystal_beta",
            LevelEntityKind::Crystal,
            [-6.0, 1.0, -15.0],
        );
        crystal_b.parent_index = Some(0);

        let mut drone = GameBundleEntitySpec::new(
            "patrol_drone_1",
            LevelEntityKind::PatrolDrone,
            [6.0, 1.5, 6.0],
        );
        drone.parent_index = Some(0);
        drone.speed = 4.5;

        let mut pillar = GameBundleEntitySpec::new(
            "cover_pillar",
            LevelEntityKind::Prop,
            [3.0, 0.0, 0.0],
        );
        pillar.parent_index = Some(0);

        let stamp = SculptStamp {
            center: [0.0, 0.0, 0.0],
            radius: 10.0,
            delta_y: 1.5,
        };

        Self {
            bundle_name: bundle_name.into(),
            biome: LevelBiome::Alpine,
            terrain_world_size: WORLD_SIZE_M,
            terrain_height_scale: 10.0,
            entities: vec![root, spawn, crystal_a, crystal_b, drone, pillar],
            sculpt_stamps: vec![stamp],
            nav_cols: 32,
            nav_rows: 32,
            nav_cell_m: 3.0,
            blocked_cells: Vec::new(),
            nav_goal_xz: None,
            sim_ticks: 60,
            dt: FIXED_DT,
            input_frames: Vec::new(),
        }
    }

    /// Fail-closed validation of bundle name, entity bounds, finite transforms, hierarchy
    /// acyclicity, navigation grid bounds, and simulation parameters.
    pub fn validate(&self) -> Result<(), GameBundleError> {
        validate_safe_name(&self.bundle_name, MAX_BUNDLE_NAME_LEN)
            .map_err(GameBundleError::InvalidBundleName)?;

        if !self.terrain_world_size.is_finite() || self.terrain_world_size <= 0.0 {
            return Err(GameBundleError::LevelFormat(
                "terrain_world_size must be finite and > 0".into(),
            ));
        }
        if !self.terrain_height_scale.is_finite() || self.terrain_height_scale < 0.0 {
            return Err(GameBundleError::LevelFormat(
                "terrain_height_scale must be finite and >= 0".into(),
            ));
        }

        if !(MIN_ENTITIES..=MAX_ENTITIES).contains(&self.entities.len()) {
            return Err(GameBundleError::InvalidEntity(format!(
                "entity count {} out of range {MIN_ENTITIES}..={MAX_ENTITIES}",
                self.entities.len()
            )));
        }

        let mut seen_names = BTreeSet::new();
        let mut spawn_count = 0usize;
        for (idx, ent) in self.entities.iter().enumerate() {
            validate_safe_name(&ent.name, MAX_ENTITY_NAME_LEN).map_err(|msg| {
                GameBundleError::InvalidEntity(format!("entity[{idx}] name invalid: {msg}"))
            })?;
            if !seen_names.insert(ent.name.as_str()) {
                return Err(GameBundleError::InvalidEntity(format!(
                    "duplicate entity name '{}'",
                    ent.name
                )));
            }
            if ent.kind == LevelEntityKind::PlayerSpawn {
                spawn_count += 1;
            }
            if let Some(parent_idx) = ent.parent_index {
                if parent_idx >= self.entities.len() {
                    return Err(GameBundleError::InvalidHierarchy(format!(
                        "entity[{idx}] ('{}') references out-of-range parent index {parent_idx}",
                        ent.name
                    )));
                }
                if parent_idx == idx {
                    return Err(GameBundleError::InvalidHierarchy(format!(
                        "entity[{idx}] ('{}') cannot parent itself",
                        ent.name
                    )));
                }
            }
            check_finite_vec3(ent.local_pos, &format!("entity[{idx}].local_pos"))?;
            check_finite_vec3(ent.rot_euler, &format!("entity[{idx}].rot_euler"))?;
            check_finite_vec3(ent.scale, &format!("entity[{idx}].scale"))?;
            if ent
                .scale
                .iter()
                .any(|&s| s <= 0.0 || s > MAX_SCALE_ABS)
            {
                return Err(GameBundleError::InvalidEntity(format!(
                    "entity[{idx}] ('{}') scale must be in (0, {MAX_SCALE_ABS}]",
                    ent.name
                )));
            }
            if !ent.mass_kg.is_finite() || ent.mass_kg <= 0.0 || ent.mass_kg > MAX_MASS_KG {
                return Err(GameBundleError::InvalidEntity(format!(
                    "entity[{idx}] ('{}') mass_kg must be finite and in (0, {MAX_MASS_KG}]",
                    ent.name
                )));
            }
            if !ent.restitution.is_finite() || !(0.0..=1.0).contains(&ent.restitution) {
                return Err(GameBundleError::InvalidEntity(format!(
                    "entity[{idx}] ('{}') restitution must be finite and in [0, 1]",
                    ent.name
                )));
            }
            if !ent.speed.is_finite() || !(0.0..=MAX_SPEED_MPS).contains(&ent.speed) {
                return Err(GameBundleError::InvalidEntity(format!(
                    "entity[{idx}] ('{}') speed must be finite and in [0, {MAX_SPEED_MPS}]",
                    ent.name
                )));
            }
        }

        if spawn_count != 1 {
            return Err(GameBundleError::InvalidEntity(format!(
                "level must contain exactly 1 PlayerSpawn entity, found {spawn_count}"
            )));
        }

        // Verify the parent_index graph is acyclic before inserting into SceneEditor.
        validate_parent_index_acyclic(&self.entities)?;

        if self.sculpt_stamps.len() > MAX_SCULPT_STAMPS {
            return Err(GameBundleError::InvalidEntity(format!(
                "sculpt_stamps count {} exceeds {MAX_SCULPT_STAMPS}",
                self.sculpt_stamps.len()
            )));
        }
        for (idx, st) in self.sculpt_stamps.iter().enumerate() {
            let center_f64 = [st.center[0] as f64, st.center[1] as f64, st.center[2] as f64];
            check_world_bounds(center_f64, &format!("sculpt_stamp[{idx}].center"))?;
            if !st.radius.is_finite() || st.radius <= 0.0 || st.radius > WORLD_SIZE_M {
                return Err(GameBundleError::InvalidEntity(format!(
                    "sculpt_stamp[{idx}].radius must be finite and in (0, {WORLD_SIZE_M}]"
                )));
            }
            if !st.delta_y.is_finite() || st.delta_y.abs() > WORLD_SIZE_M {
                return Err(GameBundleError::InvalidEntity(format!(
                    "sculpt_stamp[{idx}].delta_y must be finite and within [-{WORLD_SIZE_M}, {WORLD_SIZE_M}]"
                )));
            }
        }

        if !(MIN_NAV_DIM..=MAX_NAV_DIM).contains(&self.nav_cols)
            || !(MIN_NAV_DIM..=MAX_NAV_DIM).contains(&self.nav_rows)
        {
            return Err(GameBundleError::InvalidNavConfig(format!(
                "nav dimensions {}x{} out of range {MIN_NAV_DIM}..={MAX_NAV_DIM}",
                self.nav_cols, self.nav_rows
            )));
        }
        if !self.nav_cell_m.is_finite()
            || !(MIN_NAV_CELL_M..=MAX_NAV_CELL_M).contains(&self.nav_cell_m)
        {
            return Err(GameBundleError::InvalidNavConfig(format!(
                "nav_cell_m {} must be finite and in {MIN_NAV_CELL_M}..={MAX_NAV_CELL_M}",
                self.nav_cell_m
            )));
        }
        let max_cells = self
            .nav_cols
            .checked_mul(self.nav_rows)
            .ok_or_else(|| GameBundleError::InvalidNavConfig("nav cell count overflow".into()))?;
        if self.blocked_cells.len() > max_cells {
            return Err(GameBundleError::InvalidNavConfig(format!(
                "blocked_cells count {} exceeds grid capacity {max_cells}",
                self.blocked_cells.len()
            )));
        }
        for &(c, r) in &self.blocked_cells {
            if c >= self.nav_cols || r >= self.nav_rows {
                return Err(GameBundleError::InvalidNavConfig(format!(
                    "blocked cell ({c}, {r}) outside {}x{} grid",
                    self.nav_cols, self.nav_rows
                )));
            }
        }
        if let Some(goal) = self.nav_goal_xz
            && (!goal[0].is_finite()
                || !goal[1].is_finite()
                || goal[0].abs() > WORLD_HALF_COORD
                || goal[1].abs() > WORLD_HALF_COORD)
        {
            return Err(GameBundleError::InvalidNavConfig(format!(
                "nav_goal_xz {goal:?} must be finite and within [-{WORLD_HALF_COORD}, {WORLD_HALF_COORD}]"
            )));
        }

        if !(MIN_SIM_TICKS..=MAX_SIM_TICKS).contains(&self.sim_ticks) {
            return Err(GameBundleError::InvalidSimulationConfig(format!(
                "sim_ticks {} out of range {MIN_SIM_TICKS}..={MAX_SIM_TICKS}",
                self.sim_ticks
            )));
        }
        if !self.dt.is_finite() || !(MIN_FIXED_DT..=MAX_FIXED_DT).contains(&self.dt) {
            return Err(GameBundleError::InvalidSimulationConfig(format!(
                "dt {} must be finite and in [{MIN_FIXED_DT}, {MAX_FIXED_DT}]",
                self.dt
            )));
        }
        if !self.input_frames.is_empty() {
            if self.input_frames.len() != self.sim_ticks {
                return Err(GameBundleError::InvalidSimulationConfig(format!(
                    "input_frames len {} must equal sim_ticks {}",
                    self.input_frames.len(),
                    self.sim_ticks
                )));
            }
            for (i, frame) in self.input_frames.iter().enumerate() {
                if !frame.mouse_dx.is_finite() || !frame.mouse_dy.is_finite() {
                    return Err(GameBundleError::InvalidSimulationConfig(format!(
                        "input_frames[{i}] contains non-finite mouse delta"
                    )));
                }
            }
        }

        Ok(())
    }
}

/// Entity entry with resolved hierarchy world transform.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedBundleEntity {
    pub editor_node_id: u64,
    pub name: String,
    pub kind: LevelEntityKind,
    pub parent_name: Option<String>,
    pub local_pos: [f64; 3],
    pub world_pos: [f64; 3],
    pub rot_euler: [f64; 3],
    pub scale: [f64; 3],
    pub mass_kg: f64,
    pub restitution: f64,
    pub speed: f32,
}

/// Result of verifying `NavGrid` reachability between spawn and target goal.
#[derive(Debug, Clone, PartialEq)]
pub struct NavVerificationSummary {
    pub cols: usize,
    pub rows: usize,
    pub cell_m: f64,
    pub blocked_count: usize,
    pub start_cell: (usize, usize),
    pub goal_cell: (usize, usize),
    pub path_4way: Vec<(usize, usize)>,
    pub path_8way: Vec<(usize, usize)>,
    pub smoothed_path: Vec<(usize, usize)>,
    pub cost_8way: u64,
}

/// Summary and AssetDb handles returned by [`run_game_bundle_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct GameBundleReport {
    pub bundle_name: String,
    pub biome: LevelBiome,
    pub bundle_dir: PathBuf,
    pub level_path: PathBuf,
    pub runtime_path: PathBuf,
    pub input_tape_path: PathBuf,
    pub replay_report_path: PathBuf,
    pub manifest_path: PathBuf,
    pub level_uri: String,
    pub runtime_uri: String,
    pub input_tape_uri: String,
    pub replay_report_uri: String,
    pub manifest_uri: String,
    pub level_asset_id: AssetId,
    pub runtime_asset_id: AssetId,
    pub input_tape_asset_id: AssetId,
    pub replay_report_asset_id: AssetId,
    pub manifest_asset_id: AssetId,
    pub level_sha256: String,
    pub runtime_sha256: String,
    pub input_tape_sha256: String,
    pub replay_report_sha256: String,
    pub manifest_sha256: String,
    pub authored_digest: u64,
    pub runtime_bundle_checksum: u64,
    pub seed_tick: u64,
    pub seed_checksum: u64,
    pub run_a_checksum: u64,
    pub run_b_checksum: u64,
    pub bit_exact_replay: bool,
    pub full_delta_bytes: usize,
    pub full_delta_verified: bool,
    pub player_final_pos: [f32; 3],
    pub player_dist_moved: f32,
    pub score: usize,
    pub drones_moved: usize,
    pub entities: Vec<ResolvedBundleEntity>,
    pub nav: NavVerificationSummary,
    pub replay_report_json: String,
    pub manifest_json: String,
}

/// Returns the canonical `AssetDb` URI prefix for a bundle.
pub fn bundle_uri_prefix(bundle_name: &str) -> String {
    format!("game://bundles/{bundle_name}")
}

/// Executes the full Game Studio Level & Runtime Bundle Bridge:
/// 1. Validates `spec` and `out_dir` fail-closed.
/// 2. Authors the hierarchical level in `game_editor::SceneEditor`, resolves world transforms,
///    and compiles/roundtrips a `PlayableLevel` (`BSLEVEL 1`).
/// 3. Builds a `game_runtime::NavGrid` + `GameRuntime` PIE world, verifies 4-way and 8-way A*
///    reachability and path smoothing, and roundtrips the `BSWGAME1` runtime bundle.
/// 4. Runs a deterministic `InputTape` fixed-timestep simulation twice on fresh
///    `PlayableGame` instances and verifies bit-exact `playable_game_checksum` agreement plus
///    `FullStateDelta` (`BSWDELTA1`) binary replication integrity.
/// 5. Writes portable artifacts (`level.bslevel`, `runtime.bswgame`, `input_tape.bswtape`,
///    `replay_report.json`, `bundle_manifest.json`) to `out_dir/<bundle_name>/`.
/// 6. Registers all artifacts in `db` with DAG dependency edges and SHA-256 provenance.
pub fn run_game_bundle_bridge(
    spec: &GameBundleSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<GameBundleReport, GameBundleError> {
    spec.validate()?;
    validate_out_dir(out_dir)?;

    let bundle_dir = out_dir.join(&spec.bundle_name);
    ensure_safe_dir(out_dir)?;
    ensure_safe_dir(&bundle_dir)?;

    // 1. Author level with hierarchy/transforms in game_editor::SceneEditor.
    let (editor, resolved_entities, level) = build_editor_and_level(spec)?;
    let authored_digest = editor.authored_digest();

    let level_text = level
        .to_text()
        .map_err(|e| GameBundleError::LevelFormat(e.to_string()))?;
    let level_verified = PlayableLevel::from_text(&level_text)
        .map_err(|e| GameBundleError::LevelFormat(e.to_string()))?;
    if level_verified.entities.len() != level.entities.len() {
        return Err(GameBundleError::LevelFormat(format!(
            "BSLEVEL roundtrip entity count mismatch: {} vs {}",
            level_verified.entities.len(),
            level.entities.len()
        )));
    }

    // 2. Build NavGrid + check reachability + compile GameRuntime snapshot at resolved world positions.
    let (nav, nav_summary) = build_and_verify_navgrid(spec, &resolved_entities)?;
    let world_by_id: BTreeMap<u64, [f64; 3]> = resolved_entities
        .iter()
        .map(|ent| (ent.editor_node_id, ent.world_pos))
        .collect();
    let mut runtime = GameRuntime::new(nav);
    for node in editor.nodes.values() {
        let world_pos = *world_by_id.get(&node.id).ok_or_else(|| {
            GameBundleError::InvalidHierarchy(format!(
                "missing resolved world position for node {} ('{}')",
                node.id, node.name
            ))
        })?;
        runtime.spawn_entity(
            node.name.clone(),
            world_pos,
            [0.0; 3],
            node.mass_kg,
            node.restitution,
            node.asset_id,
        );
    }
    let runtime_bundle_checksum = runtime.state_checksum();
    let runtime_bytes = runtime.pack_portable_bundle();
    let unpacked_runtime = GameRuntime::unpack_portable_bundle(&runtime_bytes)
        .map_err(GameBundleError::RuntimeVerification)?;
    if unpacked_runtime.state_checksum() != runtime_bundle_checksum {
        return Err(GameBundleError::RuntimeVerification(format!(
            "BSWGAME1 roundtrip checksum mismatch: {:016x} vs {:016x}",
            unpacked_runtime.state_checksum(),
            runtime_bundle_checksum
        )));
    }
    if unpacked_runtime
        .nav
        .astar_path(nav_summary.start_cell, nav_summary.goal_cell)
        .is_none()
    {
        return Err(GameBundleError::NavUnreachable {
            start_cell: nav_summary.start_cell,
            goal_cell: nav_summary.goal_cell,
        });
    }

    // 3. Execute deterministic InputTape fixed-timestep simulation twice and compare checksums.
    let frames = if spec.input_frames.is_empty() {
        synthesize_deterministic_inputs(spec.sim_ticks)
    } else {
        spec.input_frames.clone()
    };

    let mut game_a = PlayableGame::from_level(Some(&level_verified), false);
    let tape = InputTape::record(&mut game_a, spec.dt, frames)
        .map_err(GameBundleError::RuntimeVerification)?;
    let run_a_checksum = playable_game_checksum(&game_a);
    if run_a_checksum != tape.expected_final_checksum {
        return Err(GameBundleError::ReplayMismatch {
            run_a: run_a_checksum,
            run_b: tape.expected_final_checksum,
        });
    }

    let tape_text = tape
        .encode_text()
        .map_err(GameBundleError::RuntimeVerification)?;
    let tape_decoded =
        InputTape::decode_text(&tape_text).map_err(GameBundleError::RuntimeVerification)?;

    let mut game_b = PlayableGame::from_level(Some(&level_verified), false);
    let baseline_world = game_b.world.clone();
    let run_b_checksum = tape_decoded
        .verify_on_game(&mut game_b)
        .map_err(GameBundleError::RuntimeVerification)?;
    if run_a_checksum != run_b_checksum {
        return Err(GameBundleError::ReplayMismatch {
            run_a: run_a_checksum,
            run_b: run_b_checksum,
        });
    }
    if game_a.world.state_checksum() != game_b.world.state_checksum() {
        return Err(GameBundleError::ReplayMismatch {
            run_a: game_a.world.state_checksum(),
            run_b: game_b.world.state_checksum(),
        });
    }
    if !game_a.player_pos.iter().all(|v| v.is_finite()) || !game_a.dist_moved.is_finite() {
        return Err(GameBundleError::RuntimeVerification(
            "simulation produced non-finite player state".into(),
        ));
    }

    // Verify BSWDELTA1 replication wire codec between initial and final runtime states.
    let full_delta = game_b.world.diff_full_delta(&baseline_world);
    let delta_bytes = full_delta
        .encode_bytes()
        .map_err(GameBundleError::RuntimeVerification)?;
    let decoded_delta =
        FullStateDelta::decode_bytes(&delta_bytes).map_err(GameBundleError::RuntimeVerification)?;
    let mut replica_world = baseline_world;
    replica_world
        .apply_full_delta(&decoded_delta)
        .map_err(GameBundleError::RuntimeVerification)?;
    let full_delta_verified = replica_world.state_checksum() == game_b.world.state_checksum();
    if !full_delta_verified {
        return Err(GameBundleError::RuntimeVerification(
            "FullStateDelta replica checksum mismatch".into(),
        ));
    }

    let level_bytes = level_text.into_bytes();
    let tape_bytes = tape_text.into_bytes();

    let level_sha256 = sha256_hex(&level_bytes);
    let runtime_sha256 = sha256_hex(&runtime_bytes);
    let input_tape_sha256 = sha256_hex(&tape_bytes);

    let level_fnv = format!("{:016x}", fnv1a_64(&level_bytes));
    let runtime_fnv = format!("{:016x}", fnv1a_64(&runtime_bytes));
    let tape_fnv = format!("{:016x}", fnv1a_64(&tape_bytes));

    let player_final_pos = game_a.player_pos;
    let player_dist_moved = game_a.dist_moved;
    let score = game_a.score();
    let drones_moved = game_a.drones_moved_count();

    // 4. Build replay verification report JSON (depends on level, runtime, input_tape).
    let replay_report_json = build_replay_report_json(
        spec,
        &level_sha256,
        &runtime_sha256,
        &input_tape_sha256,
        runtime_bundle_checksum,
        &tape,
        run_a_checksum,
        run_b_checksum,
        game_a.world.state_checksum(),
        game_b.world.state_checksum(),
        delta_bytes.len(),
        full_delta_verified,
        &nav_summary,
        player_final_pos,
        player_dist_moved,
        score,
        drones_moved,
    )?;
    let replay_report_bytes = replay_report_json.as_bytes().to_vec();
    let replay_report_sha256 = sha256_hex(&replay_report_bytes);
    let replay_report_fnv = format!("{:016x}", fnv1a_64(&replay_report_bytes));

    // 5. Build portable runtime bundle manifest JSON (depends on all four artifacts above).
    let artifacts = [
        ManifestArtifact {
            path: LEVEL_FILE,
            role: "level",
            size_bytes: level_bytes.len(),
            sha256: &level_sha256,
            fnv1a64: &level_fnv,
        },
        ManifestArtifact {
            path: RUNTIME_FILE,
            role: "runtime_snapshot",
            size_bytes: runtime_bytes.len(),
            sha256: &runtime_sha256,
            fnv1a64: &runtime_fnv,
        },
        ManifestArtifact {
            path: TAPE_FILE,
            role: "input_tape",
            size_bytes: tape_bytes.len(),
            sha256: &input_tape_sha256,
            fnv1a64: &tape_fnv,
        },
        ManifestArtifact {
            path: REPLAY_REPORT_FILE,
            role: "replay_report",
            size_bytes: replay_report_bytes.len(),
            sha256: &replay_report_sha256,
            fnv1a64: &replay_report_fnv,
        },
    ];
    let manifest_json = build_manifest_json(
        spec,
        &resolved_entities,
        &nav_summary,
        authored_digest,
        runtime_bundle_checksum,
        run_a_checksum,
        &artifacts,
    )?;
    let manifest_bytes = manifest_json.as_bytes().to_vec();
    let manifest_sha256 = sha256_hex(&manifest_bytes);
    let manifest_fnv = format!("{:016x}", fnv1a_64(&manifest_bytes));

    // 6. Write artifacts safely under out_dir/<bundle_name>/.
    let level_path = bundle_dir.join(LEVEL_FILE);
    let runtime_path = bundle_dir.join(RUNTIME_FILE);
    let input_tape_path = bundle_dir.join(TAPE_FILE);
    let replay_report_path = bundle_dir.join(REPLAY_REPORT_FILE);
    let manifest_path = bundle_dir.join(MANIFEST_FILE);

    write_safe_file(&level_path, &level_bytes)?;
    write_safe_file(&runtime_path, &runtime_bytes)?;
    write_safe_file(&input_tape_path, &tape_bytes)?;
    write_safe_file(&replay_report_path, &replay_report_bytes)?;
    write_safe_file(&manifest_path, &manifest_bytes)?;

    // 7. Register artifacts in AssetDb with strict DAG dependency edges and provenance.
    let prefix = bundle_uri_prefix(&spec.bundle_name);
    let level_uri = format!("{prefix}/{LEVEL_FILE}");
    let runtime_uri = format!("{prefix}/{RUNTIME_FILE}");
    let input_tape_uri = format!("{prefix}/{TAPE_FILE}");
    let replay_report_uri = format!("{prefix}/{REPLAY_REPORT_FILE}");
    let manifest_uri = format!("{prefix}/{MANIFEST_FILE}");

    let level_asset_id = db.upsert(
        level_uri.clone(),
        AssetKind::Scene,
        level_bytes,
        artifact_metadata(&spec.bundle_name, "bslevel", "BSLEVEL 1", &level_sha256, &level_fnv),
    );
    set_provenance(
        db,
        level_asset_id,
        "author_level",
        vec![],
        &spec.bundle_name,
        Some(authored_digest),
    )?;

    let runtime_asset_id = db.upsert(
        runtime_uri.clone(),
        AssetKind::Generic,
        runtime_bytes,
        artifact_metadata(
            &spec.bundle_name,
            "bswgame",
            "BSWGAME1",
            &runtime_sha256,
            &runtime_fnv,
        ),
    );
    db.add_dependency(runtime_asset_id, level_asset_id)
        .map_err(|e| GameBundleError::AssetDb(e.to_string()))?;
    set_provenance(
        db,
        runtime_asset_id,
        "compile_runtime",
        vec![level_sha256.clone()],
        &spec.bundle_name,
        Some(runtime_bundle_checksum),
    )?;

    let input_tape_asset_id = db.upsert(
        input_tape_uri.clone(),
        AssetKind::Script,
        tape_bytes,
        artifact_metadata(
            &spec.bundle_name,
            "bswtape",
            "BSWTAPE1",
            &input_tape_sha256,
            &tape_fnv,
        ),
    );
    db.add_dependency(input_tape_asset_id, level_asset_id)
        .map_err(|e| GameBundleError::AssetDb(e.to_string()))?;
    set_provenance(
        db,
        input_tape_asset_id,
        "record_input_tape",
        vec![level_sha256.clone()],
        &spec.bundle_name,
        Some(run_a_checksum),
    )?;

    let replay_report_asset_id = db.upsert(
        replay_report_uri.clone(),
        AssetKind::Generic,
        replay_report_bytes,
        artifact_metadata(
            &spec.bundle_name,
            "json",
            REPLAY_REPORT_SCHEMA,
            &replay_report_sha256,
            &replay_report_fnv,
        ),
    );
    db.add_dependency(replay_report_asset_id, level_asset_id)
        .map_err(|e| GameBundleError::AssetDb(e.to_string()))?;
    db.add_dependency(replay_report_asset_id, runtime_asset_id)
        .map_err(|e| GameBundleError::AssetDb(e.to_string()))?;
    db.add_dependency(replay_report_asset_id, input_tape_asset_id)
        .map_err(|e| GameBundleError::AssetDb(e.to_string()))?;
    set_provenance(
        db,
        replay_report_asset_id,
        "verify_replay",
        vec![
            level_sha256.clone(),
            runtime_sha256.clone(),
            input_tape_sha256.clone(),
        ],
        &spec.bundle_name,
        Some(run_b_checksum),
    )?;

    let manifest_asset_id = db.upsert(
        manifest_uri.clone(),
        AssetKind::Generic,
        manifest_bytes,
        artifact_metadata(
            &spec.bundle_name,
            "json",
            BUNDLE_MANIFEST_SCHEMA,
            &manifest_sha256,
            &manifest_fnv,
        ),
    );
    db.add_dependency(manifest_asset_id, level_asset_id)
        .map_err(|e| GameBundleError::AssetDb(e.to_string()))?;
    db.add_dependency(manifest_asset_id, runtime_asset_id)
        .map_err(|e| GameBundleError::AssetDb(e.to_string()))?;
    db.add_dependency(manifest_asset_id, input_tape_asset_id)
        .map_err(|e| GameBundleError::AssetDb(e.to_string()))?;
    db.add_dependency(manifest_asset_id, replay_report_asset_id)
        .map_err(|e| GameBundleError::AssetDb(e.to_string()))?;
    set_provenance(
        db,
        manifest_asset_id,
        "seal_bundle_manifest",
        vec![
            level_sha256.clone(),
            runtime_sha256.clone(),
            input_tape_sha256.clone(),
            replay_report_sha256.clone(),
        ],
        &spec.bundle_name,
        Some(run_a_checksum),
    )?;

    Ok(GameBundleReport {
        bundle_name: spec.bundle_name.clone(),
        biome: spec.biome,
        bundle_dir,
        level_path,
        runtime_path,
        input_tape_path,
        replay_report_path,
        manifest_path,
        level_uri,
        runtime_uri,
        input_tape_uri,
        replay_report_uri,
        manifest_uri,
        level_asset_id,
        runtime_asset_id,
        input_tape_asset_id,
        replay_report_asset_id,
        manifest_asset_id,
        level_sha256,
        runtime_sha256,
        input_tape_sha256,
        replay_report_sha256,
        manifest_sha256,
        authored_digest,
        runtime_bundle_checksum,
        seed_tick: tape.seed_tick,
        seed_checksum: tape.seed_checksum,
        run_a_checksum,
        run_b_checksum,
        bit_exact_replay: true,
        full_delta_bytes: delta_bytes.len(),
        full_delta_verified,
        player_final_pos,
        player_dist_moved,
        score,
        drones_moved,
        entities: resolved_entities,
        nav: nav_summary,
        replay_report_json,
        manifest_json,
    })
}

fn build_editor_and_level(
    spec: &GameBundleSpec,
) -> Result<(SceneEditor, Vec<ResolvedBundleEntity>, PlayableLevel), GameBundleError> {
    let mut editor = SceneEditor::new();
    editor.set_biome(spec.biome);
    for stamp in &spec.sculpt_stamps {
        editor.add_sculpt_stamp(*stamp);
    }

    let mut node_ids = Vec::with_capacity(spec.entities.len());
    for ent in &spec.entities {
        let id = editor.create_node(ent.name.clone(), None, ent.local_pos, ent.mass_kg);
        if let Some(node) = editor.nodes.get_mut(&id) {
            node.rot_euler = ent.rot_euler;
            node.scale = ent.scale;
            node.restitution = ent.restitution;
            node.props
                .insert("kind".to_string(), ent.kind.as_str().to_string());
            if ent.speed > 0.0 {
                node.props
                    .insert("speed".to_string(), format!("{:.3}", ent.speed));
            }
        }
        node_ids.push(id);
    }

    for (idx, ent) in spec.entities.iter().enumerate() {
        if let Some(parent_idx) = ent.parent_index {
            editor
                .reparent_node(node_ids[idx], Some(node_ids[parent_idx]))
                .map_err(GameBundleError::InvalidHierarchy)?;
        }
    }

    editor
        .validate_hierarchy()
        .map_err(GameBundleError::InvalidHierarchy)?;

    let mut resolved = Vec::with_capacity(spec.entities.len());
    let mut world_by_id = BTreeMap::new();
    for (idx, ent) in spec.entities.iter().enumerate() {
        let id = node_ids[idx];
        let world_pos = editor
            .world_position(id)
            .map_err(GameBundleError::InvalidHierarchy)?;
        check_world_bounds(world_pos, &format!("entity '{0}' world_pos", ent.name))?;
        world_by_id.insert(id, world_pos);
        resolved.push(ResolvedBundleEntity {
            editor_node_id: id,
            name: ent.name.clone(),
            kind: ent.kind,
            parent_name: ent.parent_index.map(|p| spec.entities[p].name.clone()),
            local_pos: ent.local_pos,
            world_pos,
            rot_euler: ent.rot_euler,
            scale: ent.scale,
            mass_kg: ent.mass_kg,
            restitution: ent.restitution,
            speed: ent.speed,
        });
    }

    let mut level = editor.export_playable_level(&spec.bundle_name);
    level.terrain_world_size = spec.terrain_world_size;
    level.terrain_height_scale = spec.terrain_height_scale;
    for entity in &mut level.entities {
        if let Some(&wp) = world_by_id.get(&entity.id) {
            entity.pos = [wp[0] as f32, wp[1] as f32, wp[2] as f32];
            if entity.kind == LevelEntityKind::PlayerSpawn {
                level.player_spawn = entity.pos;
            }
        }
    }
    level
        .validate()
        .map_err(|e| GameBundleError::LevelFormat(e.to_string()))?;

    Ok((editor, resolved, level))
}

fn build_and_verify_navgrid(
    spec: &GameBundleSpec,
    entities: &[ResolvedBundleEntity],
) -> Result<(NavGrid, NavVerificationSummary), GameBundleError> {
    let mut nav = NavGrid::new(spec.nav_cols, spec.nav_rows, spec.nav_cell_m);
    let half_x = (spec.nav_cols as f64 * spec.nav_cell_m) * 0.5;
    let half_z = (spec.nav_rows as f64 * spec.nav_cell_m) * 0.5;
    let to_nav_xz = |xz: [f64; 2]| [xz[0] + half_x, xz[1] + half_z];

    let spawn = entities
        .iter()
        .find(|e| e.kind == LevelEntityKind::PlayerSpawn)
        .ok_or_else(|| GameBundleError::InvalidEntity("missing PlayerSpawn entity".into()))?;
    let start_cell = nav
        .world_to_cell(to_nav_xz([spawn.world_pos[0], spawn.world_pos[2]]))
        .ok_or_else(|| {
            GameBundleError::InvalidNavConfig(format!(
                "player spawn {:?} falls outside navgrid bounds",
                [spawn.world_pos[0], spawn.world_pos[2]]
            ))
        })?;

    let goal_xz = if let Some(explicit) = spec.nav_goal_xz {
        explicit
    } else if let Some(crystal) = entities.iter().find(|e| e.kind == LevelEntityKind::Crystal) {
        [crystal.world_pos[0], crystal.world_pos[2]]
    } else if let Some(other) = entities
        .iter()
        .find(|e| e.kind != LevelEntityKind::PlayerSpawn && e.kind != LevelEntityKind::Prop)
    {
        [other.world_pos[0], other.world_pos[2]]
    } else {
        return Err(GameBundleError::InvalidNavConfig(
            "no crystal/non-prop goal entity and nav_goal_xz is None".into(),
        ));
    };
    let goal_cell = nav.world_to_cell(to_nav_xz(goal_xz)).ok_or_else(|| {
        GameBundleError::InvalidNavConfig(format!(
            "nav goal {goal_xz:?} falls outside navgrid bounds"
        ))
    })?;

    let mut blocked_set = BTreeSet::new();
    for &cell in &spec.blocked_cells {
        blocked_set.insert(cell);
    }
    // Block cells occupied by Prop obstacles so pathfinding matches PlayableGame::from_level.
    for ent in entities {
        if ent.kind == LevelEntityKind::Prop {
            let cell = nav
                .world_to_cell(to_nav_xz([ent.world_pos[0], ent.world_pos[2]]))
                .ok_or_else(|| {
                    GameBundleError::InvalidNavConfig(format!(
                        "prop '{}' position falls outside navgrid bounds",
                        ent.name
                    ))
                })?;
            blocked_set.insert(cell);
        }
    }
    for &(c, r) in &blocked_set {
        nav.set_blocked(c, r, true);
    }

    let path_4way = nav
        .astar_path(start_cell, goal_cell)
        .ok_or(GameBundleError::NavUnreachable {
            start_cell,
            goal_cell,
        })?;
    let path_8way = nav
        .astar_path_8way(start_cell, goal_cell)
        .ok_or(GameBundleError::NavUnreachable {
            start_cell,
            goal_cell,
        })?;
    let cost_8way = NavGrid::path_cost_8way(&path_8way)
        .ok_or_else(|| GameBundleError::RuntimeVerification("invalid 8-way path cost".into()))?;
    let smoothed_path = nav.smooth_path(&path_8way);

    let summary = NavVerificationSummary {
        cols: spec.nav_cols,
        rows: spec.nav_rows,
        cell_m: spec.nav_cell_m,
        blocked_count: blocked_set.len(),
        start_cell,
        goal_cell,
        path_4way,
        path_8way,
        smoothed_path,
        cost_8way,
    };
    Ok((nav, summary))
}

fn synthesize_deterministic_inputs(sim_ticks: usize) -> Vec<InputState> {
    let mut frames = Vec::with_capacity(sim_ticks);
    for i in 0..sim_ticks {
        let phase = (i / 30) % 4;
        frames.push(InputState {
            forward: true,
            sprint: true,
            left: phase == 2,
            right: phase == 1,
            jump: i > 0 && i % 45 == 0,
            ..InputState::default()
        });
    }
    frames
}

struct ManifestArtifact<'a> {
    path: &'a str,
    role: &'a str,
    size_bytes: usize,
    sha256: &'a str,
    fnv1a64: &'a str,
}

#[allow(clippy::too_many_arguments)]
fn build_replay_report_json(
    spec: &GameBundleSpec,
    level_sha256: &str,
    runtime_sha256: &str,
    input_tape_sha256: &str,
    runtime_bundle_checksum: u64,
    tape: &InputTape,
    run_a_checksum: u64,
    run_b_checksum: u64,
    runtime_state_checksum_a: u64,
    runtime_state_checksum_b: u64,
    full_delta_bytes: usize,
    full_delta_verified: bool,
    nav: &NavVerificationSummary,
    player_final_pos: [f32; 3],
    player_dist_moved: f32,
    score: usize,
    drones_moved: usize,
) -> Result<String, GameBundleError> {
    let mut root = BTreeMap::new();
    root.insert("schema".into(), JsonValue::String(REPLAY_REPORT_SCHEMA.into()));
    root.insert("bundle_name".into(), JsonValue::String(spec.bundle_name.clone()));
    root.insert("sim_ticks".into(), JsonValue::Int(spec.sim_ticks as i64));
    root.insert("dt".into(), JsonValue::Float(f64::from(spec.dt)));
    root.insert("seed_tick".into(), JsonValue::Int(tape.seed_tick as i64));
    root.insert(
        "seed_checksum".into(),
        JsonValue::String(format!("{:016x}", tape.seed_checksum)),
    );
    root.insert(
        "runtime_bundle_checksum".into(),
        JsonValue::String(format!("{runtime_bundle_checksum:016x}")),
    );
    root.insert(
        "run_a_checksum".into(),
        JsonValue::String(format!("{run_a_checksum:016x}")),
    );
    root.insert(
        "run_b_checksum".into(),
        JsonValue::String(format!("{run_b_checksum:016x}")),
    );
    root.insert(
        "runtime_state_checksum_a".into(),
        JsonValue::String(format!("{runtime_state_checksum_a:016x}")),
    );
    root.insert(
        "runtime_state_checksum_b".into(),
        JsonValue::String(format!("{runtime_state_checksum_b:016x}")),
    );
    root.insert("bit_exact_match".into(), JsonValue::Bool(run_a_checksum == run_b_checksum));
    root.insert("full_delta_bytes".into(), JsonValue::Int(full_delta_bytes as i64));
    root.insert("full_delta_verified".into(), JsonValue::Bool(full_delta_verified));
    root.insert("nav_reachable".into(), JsonValue::Bool(true));
    root.insert("nav_path_len_4way".into(), JsonValue::Int(nav.path_4way.len() as i64));
    root.insert("nav_path_len_8way".into(), JsonValue::Int(nav.path_8way.len() as i64));
    root.insert("nav_smoothed_len".into(), JsonValue::Int(nav.smoothed_path.len() as i64));
    root.insert("nav_cost_8way".into(), JsonValue::Int(nav.cost_8way as i64));
    root.insert(
        "player_final_pos".into(),
        JsonValue::Array(
            player_final_pos
                .iter()
                .map(|&v| JsonValue::Float(f64::from(v)))
                .collect(),
        ),
    );
    root.insert(
        "player_dist_moved".into(),
        JsonValue::Float(f64::from(player_dist_moved)),
    );
    root.insert("score".into(), JsonValue::Int(score as i64));
    root.insert("drones_moved".into(), JsonValue::Int(drones_moved as i64));

    let mut inputs = BTreeMap::new();
    inputs.insert("level_sha256".into(), JsonValue::String(level_sha256.into()));
    inputs.insert("runtime_sha256".into(), JsonValue::String(runtime_sha256.into()));
    inputs.insert("input_tape_sha256".into(), JsonValue::String(input_tape_sha256.into()));
    root.insert("inputs".into(), JsonValue::Object(inputs));

    let mut json = to_json_pretty(&JsonValue::Object(root))
        .map_err(|e| GameBundleError::Serialization(e.to_string()))?;
    json.push('\n');
    Ok(json)
}

fn build_manifest_json(
    spec: &GameBundleSpec,
    entities: &[ResolvedBundleEntity],
    nav: &NavVerificationSummary,
    authored_digest: u64,
    runtime_bundle_checksum: u64,
    replay_checksum: u64,
    artifacts: &[ManifestArtifact<'_>],
) -> Result<String, GameBundleError> {
    let mut root = BTreeMap::new();
    root.insert("schema".into(), JsonValue::String(BUNDLE_MANIFEST_SCHEMA.into()));
    root.insert("bundle_name".into(), JsonValue::String(spec.bundle_name.clone()));
    root.insert("biome".into(), JsonValue::String(spec.biome.as_str().into()));
    root.insert("world_size_m".into(), JsonValue::Float(f64::from(WORLD_SIZE_M)));
    root.insert("entity_count".into(), JsonValue::Int(entities.len() as i64));
    root.insert(
        "authored_digest".into(),
        JsonValue::String(format!("{authored_digest:016x}")),
    );
    root.insert(
        "runtime_bundle_checksum".into(),
        JsonValue::String(format!("{runtime_bundle_checksum:016x}")),
    );
    root.insert(
        "replay_checksum".into(),
        JsonValue::String(format!("{replay_checksum:016x}")),
    );

    let ent_values = entities
        .iter()
        .map(|e| {
            let mut obj = BTreeMap::new();
            obj.insert("id".into(), JsonValue::Int(e.editor_node_id as i64));
            obj.insert("name".into(), JsonValue::String(e.name.clone()));
            obj.insert("kind".into(), JsonValue::String(e.kind.as_str().into()));
            obj.insert(
                "parent".into(),
                match &e.parent_name {
                    Some(p) => JsonValue::String(p.clone()),
                    None => JsonValue::Null,
                },
            );
            obj.insert("local_pos".into(), vec3_json(e.local_pos));
            obj.insert("world_pos".into(), vec3_json(e.world_pos));
            obj.insert("rot_euler".into(), vec3_json(e.rot_euler));
            obj.insert("scale".into(), vec3_json(e.scale));
            obj.insert("mass_kg".into(), JsonValue::Float(e.mass_kg));
            obj.insert("restitution".into(), JsonValue::Float(e.restitution));
            obj.insert("speed".into(), JsonValue::Float(f64::from(e.speed)));
            JsonValue::Object(obj)
        })
        .collect();
    root.insert("entities".into(), JsonValue::Array(ent_values));

    let mut nav_obj = BTreeMap::new();
    nav_obj.insert("cols".into(), JsonValue::Int(nav.cols as i64));
    nav_obj.insert("rows".into(), JsonValue::Int(nav.rows as i64));
    nav_obj.insert("cell_m".into(), JsonValue::Float(nav.cell_m));
    nav_obj.insert("blocked_count".into(), JsonValue::Int(nav.blocked_count as i64));
    nav_obj.insert("start_cell".into(), cell_json(nav.start_cell));
    nav_obj.insert("goal_cell".into(), cell_json(nav.goal_cell));
    nav_obj.insert("cost_8way".into(), JsonValue::Int(nav.cost_8way as i64));
    nav_obj.insert(
        "smoothed_path".into(),
        JsonValue::Array(nav.smoothed_path.iter().copied().map(cell_json).collect()),
    );
    root.insert("nav".into(), JsonValue::Object(nav_obj));

    let artifact_values = artifacts
        .iter()
        .map(|a| {
            let mut obj = BTreeMap::new();
            obj.insert("path".into(), JsonValue::String(a.path.into()));
            obj.insert("role".into(), JsonValue::String(a.role.into()));
            obj.insert("size_bytes".into(), JsonValue::Int(a.size_bytes as i64));
            obj.insert("sha256".into(), JsonValue::String(a.sha256.into()));
            obj.insert("fnv1a64".into(), JsonValue::String(a.fnv1a64.into()));
            JsonValue::Object(obj)
        })
        .collect();
    root.insert("artifacts".into(), JsonValue::Array(artifact_values));

    let mut json = to_json_pretty(&JsonValue::Object(root))
        .map_err(|e| GameBundleError::Serialization(e.to_string()))?;
    json.push('\n');
    Ok(json)
}

fn vec3_json(v: [f64; 3]) -> JsonValue {
    JsonValue::Array(v.iter().map(|&c| JsonValue::Float(c)).collect())
}

fn cell_json(c: (usize, usize)) -> JsonValue {
    JsonValue::Array(vec![JsonValue::Int(c.0 as i64), JsonValue::Int(c.1 as i64)])
}

fn artifact_metadata(
    bundle_name: &str,
    format: &str,
    schema: &str,
    sha256: &str,
    fnv1a64: &str,
) -> BTreeMap<String, String> {
    let mut meta = BTreeMap::new();
    meta.insert("bundle".into(), bundle_name.into());
    meta.insert("format".into(), format.into());
    meta.insert("schema".into(), schema.into());
    meta.insert("sha256".into(), sha256.into());
    meta.insert("fnv1a64".into(), fnv1a64.into());
    meta
}

fn set_provenance(
    db: &mut AssetDb,
    asset_id: AssetId,
    transform_id: &str,
    parent_hashes: Vec<String>,
    bundle_name: &str,
    checksum: Option<u64>,
) -> Result<(), GameBundleError> {
    let mut params = BTreeMap::new();
    params.insert("bundle".into(), bundle_name.into());
    if let Some(c) = checksum {
        params.insert("checksum".into(), format!("{c:016x}"));
    }
    let prov = ProvenanceRecord::new(
        BRIDGE_TOOL_NAME,
        BRIDGE_TOOL_VERSION,
        transform_id,
        parent_hashes,
        params,
    );
    db.set_provenance(asset_id, prov)
        .map_err(|e| GameBundleError::AssetDb(e.to_string()))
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
    if is_windows_reserved_name(name) {
        return Err(format!("'{name}' is a reserved device name"));
    }
    Ok(())
}

fn is_windows_reserved_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    matches!(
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
    )
}

fn validate_out_dir(out_dir: &Path) -> Result<(), GameBundleError> {
    if out_dir.as_os_str().is_empty() {
        return Err(GameBundleError::InvalidPath("out_dir must not be empty".into()));
    }
    let text = out_dir
        .to_str()
        .ok_or_else(|| GameBundleError::InvalidPath("out_dir must be valid UTF-8".into()))?;
    if text.chars().any(char::is_control) {
        return Err(GameBundleError::InvalidPath(
            "out_dir must not contain control characters".into(),
        ));
    }
    for comp in out_dir.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(GameBundleError::InvalidPath(format!(
                "out_dir must not contain parent traversal ('..'): {text}"
            )));
        }
    }
    Ok(())
}

fn ensure_safe_dir(dir: &Path) -> Result<(), GameBundleError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(GameBundleError::InvalidPath(format!(
                    "refusing symlink directory {}",
                    dir.display()
                )));
            }
            if !meta.is_dir() {
                return Err(GameBundleError::InvalidPath(format!(
                    "output path is not a directory: {}",
                    dir.display()
                )));
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => fs::create_dir_all(dir)
            .map_err(|e| GameBundleError::Io(format!("create_dir_all {}: {e}", dir.display()))),
        Err(err) => Err(GameBundleError::Io(format!(
            "stat {}: {err}",
            dir.display()
        ))),
    }
}

fn write_safe_file(path: &Path, bytes: &[u8]) -> Result<(), GameBundleError> {
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(GameBundleError::InvalidPath(format!(
            "refusing to overwrite symlink {}",
            path.display()
        )));
    }
    // Rename a new file into place. Writing in place would also change a level
    // saved under another hard link to the previous file.
    let io = |e: &dyn fmt::Display| GameBundleError::Io(format!("write {}: {e}", path.display()));
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io(&"missing folder or file name"));
    };
    // The caller checked this folder. Its ancestors may still be links, which
    // `atomic_write` refuses. A relative file name has an empty parent.
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let parent = parent.canonical().map_err(|e| io(&e))?;
    bridge_support::atomic_write(&parent.join(name), bytes).map_err(|e| io(&e))
}

fn validate_parent_index_acyclic(entities: &[GameBundleEntitySpec]) -> Result<(), GameBundleError> {
    let mut verified = BTreeSet::new();
    for idx in 0..entities.len() {
        if verified.contains(&idx) {
            continue;
        }
        let mut visiting = BTreeSet::new();
        let mut cur = Some(idx);
        while let Some(node_idx) = cur {
            if verified.contains(&node_idx) {
                break;
            }
            if !visiting.insert(node_idx) {
                return Err(GameBundleError::InvalidHierarchy(format!(
                    "hierarchy cycle detected involving entity[{node_idx}] ('{}')",
                    entities[node_idx].name
                )));
            }
            cur = entities[node_idx].parent_index;
        }
        verified.extend(visiting);
    }
    Ok(())
}

fn check_finite_vec3(v: [f64; 3], field: &str) -> Result<(), GameBundleError> {
    if v.iter().all(|c| c.is_finite()) {
        Ok(())
    } else {
        Err(GameBundleError::InvalidEntity(format!(
            "non-finite float in {field}: {v:?}"
        )))
    }
}

fn check_world_bounds(v: [f64; 3], field: &str) -> Result<(), GameBundleError> {
    check_finite_vec3(v, field)?;
    if v[0].abs() > WORLD_HALF_COORD
        || v[2].abs() > WORLD_HALF_COORD
        || !(MIN_WORLD_Y..=MAX_WORLD_Y).contains(&v[1])
    {
        return Err(GameBundleError::InvalidEntity(format!(
            "{field} {v:?} outside world bounds (x,z in [-{WORLD_HALF_COORD}, {WORLD_HALF_COORD}], y in [{MIN_WORLD_Y}, {MAX_WORLD_Y}])"
        )));
    }
    Ok(())
}
