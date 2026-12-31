//! Playable 3D third-person runner integrated with `GameRuntime` ECS, `NavGrid` A* patrol drones,
//! `AssetDb` / `LiveDocument` asset tracking, and `adaptive-geom` Cluster DAG + Voxel GI rendering.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, Instant};

use adaptive_geom::{
    BiomePropKind, CameraView, ClusterDag, CutConfig, CutSelection, SourceMesh, VoxelBrickLod,
    VoxelGiGrid,
};
use asset_db::{AssetId, AssetKind, fnv1a_64};
use live_link::LiveDocument;
use live_link::generate_synthetic_dem_ascii;
use live_link::level::{LevelBiome, LevelEntity, LevelEntityKind, PlayableLevel, SculptStamp};

use self::gpu::RendererChoice;
use crate::audio_fx::{GameAudioEngine, GameAudioKind};
use crate::physics::{
    BodyDrive, BodyId, EnginePhysicsWorld, KinematicFallback, PhysicsSettings, PhysicsWorld,
    TerrainField, sample_terrain_height, sample_terrain_height_rect,
};
use crate::GameRuntime;
use crate::NavGrid;
use crate::win32_game::{InputState, Placement, Win32GameWindow};

mod contact;
pub mod gpu;
mod hud;
mod jewel;
mod landscape;
mod groundcover;
mod material;
mod runner;
mod scenery;
mod sky;
pub use material::RunnerMaterial;

pub const GAME_WIDTH: usize = 1280;
pub const GAME_HEIGHT: usize = 720;
pub const FIXED_DT: f32 = 1.0 / 60.0;

const TERRAIN_GRID_N: usize = 64;
const TERRAIN_WORLD_SIZE: f32 = 96.0;
const TERRAIN_HEIGHT_SCALE: f32 = 10.0;
const WORLD_HALF: f32 = TERRAIN_WORLD_SIZE * 0.5;
const NAV_SIZE: usize = 32;
const NAV_CELL_M: f64 = (TERRAIN_WORLD_SIZE as f64) / (NAV_SIZE as f64);
const CRYSTAL_COLLECT_RADIUS: f32 = 2.4;
const PLAYER_GRAVITY: f32 = -22.0;
const PLAYER_WALK_SPEED: f32 = 12.0;
const PLAYER_SPRINT_SPEED: f32 = 19.0;
const PLAYER_JUMP_VEL: f32 = 9.8;
const PLAYER_RADIUS: f32 = 0.55;
const PLAYER_HEIGHT: f32 = 1.8;
const PLAYER_MASS_KG: f32 = 75.0;
/// Cylinder half-height of the runner's capsule: `PLAYER_HEIGHT` tall with `PLAYER_RADIUS` caps.
const PLAYER_CAPSULE_HALF_HEIGHT: f32 = PLAYER_HEIGHT * 0.5 - PLAYER_RADIUS;

const CAM_TARGET_HEIGHT: f32 = 1.55;
const CAM_TORSO_HEIGHT: f32 = 1.02;
const CAM_DEFAULT_DIST: f32 = 9.2;
const CAM_BASE_HEIGHT_OFFSET: f32 = 1.8;
const CAM_MIN_FRAC: f32 = 0.26;
const CAM_EYE_CLEARANCE: f32 = 1.20;
const CAM_RAY_CLEARANCE: f32 = 0.30;
const CAM_EYE_FOOTPRINT_RADIUS: f32 = 0.45;
const CAM_RAY_SAMPLES: usize = 32;
const CAM_MARCH_STEPS: usize = 16;
const CAM_BINARY_ITERS: usize = 6;
const CAM_FOLLOW_HORIZ_RATE: f32 = 12.0;
const CAM_FOLLOW_VERT_GROUND_RATE: f32 = 10.0;
const CAM_FOLLOW_VERT_AIR_RATE: f32 = 8.5;
const CAM_PULL_IN_RATE: f32 = 12.0;
const CAM_FAST_PULL_IN_RATE: f32 = 28.0;
const CAM_RECOVER_DIST_RATE: f32 = 4.5;
const CAM_RECOVER_LIFT_RATE: f32 = 4.0;
const CAM_MAX_PITCH_RATIO: f32 = 2.6;
const CAM_MAX_PIVOT_LAG_XZ: f32 = 2.5;
const CAM_MAX_PIVOT_LAG_Y: f32 = 3.0;

/// Session options for [`PlayableGame`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlayConfig {
    /// Route the runner's vertical integration and grounding through
    /// [`EnginePhysicsWorld`] (solid ground plus an upright 75 kg capsule) instead
    /// of the default [`KinematicFallback`]. The default keeps the original kinematic runner
    /// bit-for-bit. Horizontal steering, slope sliding and prop pushes stay in gameplay code
    /// for both backends.
    pub use_engine_physics: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BiomeTheme {
    pub biome: LevelBiome,
    pub label: &'static str,
    pub prop_kind: BiomePropKind,
    /// Zenith, display RGB in 0..=255 like the other `sky_*` and cloud colours.
    pub sky_top: [f32; 3],
    /// Clear sky just above the haze band.
    pub sky_horizon: [f32; 3],
    /// Below the horizon, beyond the edge of the terrain.
    pub sky_deep: [f32; 3],
    /// Sunlight scattered around the sun and along the horizon beneath it.
    pub sky_glow: [f32; 3],
    pub cloud_color: [f32; 3],
    /// Horizon haze that distant geometry fades into, display RGB in 0..=1.
    pub fog_color: [f32; 3],
    pub sun_color: [f32; 3],
    pub terrain_low_tint: [f32; 3],
    pub terrain_mid_tint: [f32; 3],
    pub terrain_high_tint: [f32; 3],
    pub canopy_trees: usize,
    pub canopy_seed: u64,
    pub canopy_tint: [f32; 3],
}

impl Default for BiomeTheme {
    fn default() -> Self {
        Self::from_biome(LevelBiome::Alpine)
    }
}

impl BiomeTheme {
    pub fn from_biome(biome: LevelBiome) -> Self {
        match biome {
            LevelBiome::Alpine => Self {
                biome,
                label: "ALPINE",
                prop_kind: BiomePropKind::AlpinePine,
                sky_top: [28.0, 72.0, 140.0],
                sky_horizon: [122.0, 170.0, 210.0],
                sky_deep: [88.0, 118.0, 146.0],
                sky_glow: [255.0, 228.0, 184.0],
                cloud_color: [246.0, 248.0, 250.0],
                fog_color: [0.73, 0.81, 0.87],
                sun_color: [1.15, 1.08, 0.96],
                terrain_low_tint: [0.16, 0.42, 0.16],
                terrain_mid_tint: [0.42, 0.41, 0.44],
                terrain_high_tint: [0.88, 0.91, 0.95],
                canopy_trees: 20,
                canopy_seed: 77,
                canopy_tint: [1.0, 1.0, 1.0],
            },
            LevelBiome::Forest => Self {
                biome,
                label: "FOREST",
                prop_kind: BiomePropKind::RedwoodTrunkCanopy,
                sky_top: [26.0, 80.0, 100.0],
                sky_horizon: [118.0, 172.0, 160.0],
                sky_deep: [58.0, 94.0, 84.0],
                sky_glow: [255.0, 234.0, 176.0],
                cloud_color: [234.0, 240.0, 218.0],
                fog_color: [0.70, 0.79, 0.70],
                sun_color: [1.10, 1.12, 0.92],
                terrain_low_tint: [0.11, 0.34, 0.12],
                terrain_mid_tint: [0.22, 0.37, 0.16],
                terrain_high_tint: [0.44, 0.40, 0.28],
                canopy_trees: 32,
                canopy_seed: 1337,
                canopy_tint: [0.88, 1.12, 0.78],
            },
            LevelBiome::Volcanic => Self {
                biome,
                label: "VOLCANIC",
                prop_kind: BiomePropKind::BasaltPillar,
                sky_top: [36.0, 20.0, 32.0],
                sky_horizon: [142.0, 62.0, 48.0],
                sky_deep: [68.0, 26.0, 24.0],
                sky_glow: [255.0, 172.0, 92.0],
                cloud_color: [56.0, 34.0, 40.0],
                fog_color: [0.80, 0.43, 0.26],
                sun_color: [1.28, 0.86, 0.62],
                terrain_low_tint: [0.62, 0.20, 0.08],
                terrain_mid_tint: [0.18, 0.16, 0.18],
                terrain_high_tint: [0.34, 0.28, 0.26],
                canopy_trees: 6,
                canopy_seed: 9001,
                canopy_tint: [0.55, 0.38, 0.32],
            },
        }
    }

    pub fn from_level(level: &PlayableLevel) -> Self {
        if level.biome != LevelBiome::Alpine {
            return Self::from_biome(level.biome);
        }
        let lower = level.name.to_ascii_lowercase();
        if lower.contains("forest") || lower.contains("redwood") {
            Self::from_biome(LevelBiome::Forest)
        } else if lower.contains("volcanic") || lower.contains("basalt") {
            Self::from_biome(LevelBiome::Volcanic)
        } else {
            Self::from_biome(LevelBiome::Alpine)
        }
    }
}

#[derive(Clone, Debug)]
pub struct PropObstacle {
    pub id: usize,
    pub entity_id: u64,
    pub pos: [f32; 3],
    pub radius: f32,
    pub height: f32,
    pub yaw: f32,
    pub kind: BiomePropKind,
}

#[derive(Clone, Debug)]
pub struct VfxParticle {
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub color: [f32; 3],
    pub age: f32,
    pub life: f32,
    pub size: f32,
}

#[derive(Clone, Debug)]
pub struct VfxBurst {
    pub origin: [f32; 3],
    pub particles: Vec<VfxParticle>,
}

impl VfxBurst {
    pub fn spawn(origin: [f32; 3], color: [f32; 3], count: usize, speed: f32, seed: u64) -> Self {
        let mut s = seed ^ 0x9E37_79B9_7F4A_7C15;
        let mut next_f = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s & 0x00FF_FFFF) as f32 / 16_777_216.0
        };
        let mut particles = Vec::with_capacity(count);
        for _ in 0..count {
            let theta = next_f() * std::f32::consts::TAU;
            let spd = speed * (0.45 + 0.75 * next_f());
            let up = speed * (0.55 + 0.65 * next_f());
            particles.push(VfxParticle {
                pos: [origin[0], origin[1] + 0.25, origin[2]],
                vel: [theta.cos() * spd, up, theta.sin() * spd],
                color,
                age: 0.0,
                life: 0.45 + 0.30 * next_f(),
                size: 0.12 + 0.08 * next_f(),
            });
        }
        Self { origin, particles }
    }
}

#[derive(Clone, Debug)]
pub struct CrystalNode {
    pub id: usize,
    pub entity_id: u64,
    pub pos: [f32; 3],
    pub collected: bool,
}

#[derive(Clone, Debug)]
pub struct PatrolDrone {
    pub id: usize,
    pub entity_id: u64,
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub yaw: f32,
    pub speed: f32,
    pub waypoints: Vec<(usize, usize)>,
    pub wp_idx: usize,
    pub path: Vec<(usize, usize)>,
    pub path_cursor: usize,
    pub steps_taken: u64,
    pub dist_moved: f32,
}

#[derive(Clone, Debug)]
pub struct GameSmokeReport {
    pub frames: usize,
    pub score: usize,
    pub total_crystals: usize,
    pub health: i32,
    pub dist_moved: f32,
    pub distinct_hashes: usize,
    pub adaptive_tris: usize,
    pub voxel_bricks: usize,
    pub drone_steps: u64,
    pub drones_moved: usize,
    pub asset_count: usize,
    pub core_copies: usize,
    pub window_backend: &'static str,
}

/// A host-simulated box in world metres. The three vectors point from the
/// center to the positive X, Y and Z faces in the body's current orientation.
#[derive(Clone, Copy, Debug)]
pub struct SolvedBox {
    pub entity_id: u64,
    pub half_axes: [[f32; 3]; 3],
}

pub struct PlayableGame {
    pub world: GameRuntime,
    pub solved_box: Option<SolvedBox>,
    pub live_doc: LiveDocument,
    runner_slot: material::RunnerSlot,
    pub asset_ids: BTreeMap<String, AssetId>,
    pub asset_count: usize,
    pub core_copies: usize,

    pub dag: ClusterDag,
    pub gi_grid: VoxelGiGrid,
    /// Set false to compare with the original opaque ground discs.
    pub contact_shadows: bool,
    pub cut_config: CutConfig,
    pub last_cut: CutSelection,
    terrain_heights: Vec<f32>,
    terrain_world_size_x: f32,
    terrain_world_size_z: f32,

    pub player_entity_id: u64,
    pub player_pos: [f32; 3],
    pub player_vel: [f32; 3],
    pub player_yaw: f32,
    pub cam_yaw: f32,
    pub cam_pitch: f32,
    pub cam_eye: [f32; 3],
    pub grounded: bool,
    pub health: i32,
    pub invuln_timer: f32,
    pub dist_moved: f32,
    pub elapsed_secs: f32,
    pub run_phase: f32,

    pub crystals: Vec<CrystalNode>,
    pub drones: Vec<PatrolDrone>,
    pub props: Vec<PropObstacle>,
    pub biome_theme: BiomeTheme,
    pub audio: GameAudioEngine,
    pub audio_muted: bool,
    pub combo: u32,
    pub stamina: f32,
    pub vfx_bursts: Vec<VfxBurst>,
    pub hot_reload_toast: Option<String>,
    pub authored_level: Option<PlayableLevel>,
    pub campaign_levels: Vec<PlayableLevel>,
    pub campaign_index: usize,
    pub corrupt_mode: bool,

    combo_timer: f32,
    footstep_phase_accum: f32,
    drone_alert_cooldowns: Vec<f32>,
    mission_completed_at: Option<f32>,
    habit: bool,
    /// Changes whenever the level geometry does, and never repeats within a process.
    scene_id: u64,
    hot_reload_toast_timer: f32,
    sim_tick: u64,
    cam_pivot: [f32; 3],
    cam_arm_frac: f32,
    cam_lift_y: f32,
    depth_buf: Vec<f32>,
    config: PlayConfig,
    physics: Box<dyn PhysicsWorld>,
    player_body: BodyId,
}

impl Default for PlayableGame {
    fn default() -> Self {
        Self::new()
    }
}

impl PlayableGame {
    pub fn new() -> Self {
        Self::with_corrupt(false)
    }

    pub fn with_corrupt(corrupt_mode: bool) -> Self {
        Self::from_level(None, corrupt_mode)
    }

    pub fn from_level(level: Option<&PlayableLevel>, corrupt_mode: bool) -> Self {
        Self::build(level, corrupt_mode, false, PlayConfig::default())
    }

    /// The default demo session with explicit [`PlayConfig`] options.
    pub fn with_config(config: PlayConfig) -> Self {
        Self::from_level_with_config(None, false, config)
    }

    pub fn from_level_with_config(
        level: Option<&PlayableLevel>,
        corrupt_mode: bool,
        config: PlayConfig,
    ) -> Self {
        Self::build(level, corrupt_mode, false, config)
    }

    pub fn play_config(&self) -> PlayConfig {
        self.config
    }

    /// The physics world driving the runner. Rebuilt by every [`PlayableGame::reset`].
    pub fn physics(&self) -> &dyn PhysicsWorld {
        self.physics.as_ref()
    }

    /// The runner's body inside [`PlayableGame::physics`].
    pub fn player_body(&self) -> BodyId {
        self.player_body
    }

    /// Horizontal terrain span `(world_size_x, world_size_z)` in metres.
    pub fn terrain_world_extent(&self) -> (f32, f32) {
        (self.terrain_world_size_x, self.terrain_world_size_z)
    }

    /// A copy of the current level's ground heightfield.
    pub fn terrain_field(&self) -> TerrainField {
        if self.terrain_world_size_x == self.terrain_world_size_z {
            TerrainField::new(
                TERRAIN_GRID_N,
                self.terrain_world_size_x,
                self.terrain_heights.clone(),
            )
        } else {
            TerrainField::new_rect(
                TERRAIN_GRID_N,
                self.terrain_world_size_x,
                self.terrain_world_size_z,
                self.terrain_heights.clone(),
            )
        }
        .expect("level terrain is a finite 64x64 grid")
    }

    /// Runner physics: `PLAYER_GRAVITY`, the 2 m world-edge margin, 0.45 m step-down snap and
    /// 0.18 m unground gap.
    pub fn physics_settings() -> PhysicsSettings {
        PhysicsSettings {
            gravity_y: PLAYER_GRAVITY,
            edge_margin_m: 2.0,
            snap_down_m: 0.45,
            unground_gap_m: 0.18,
        }
    }

    fn new_physics(&self) -> Box<dyn PhysicsWorld> {
        let settings = Self::physics_settings();
        let mut physics: Box<dyn PhysicsWorld> = if self.config.use_engine_physics {
            Box::new(EnginePhysicsWorld::new(settings).expect("the runner's gravity is a number"))
        } else {
            Box::new(KinematicFallback::new(settings))
        };
        physics.add_heightfield(&self.terrain_field());
        physics
    }

    /// Check the standalone ground placements understood by Habit.
    pub fn validate_habit(level: &PlayableLevel) -> Result<(), String> {
        use LevelEntityKind::*;
        level.validate().map_err(|e| e.to_string())?;
        if level.terrain_world_size != TERRAIN_WORLD_SIZE
            || level
                .terrain_world_size_z
                .is_some_and(|size_z| size_z != TERRAIN_WORLD_SIZE)
            || level.terrain_height_scale != TERRAIN_HEIGHT_SCALE
            || level.heightfield.is_some()
            || level.entities.len() > 256 || level.sculpt_stamps.len() > 256
        {
            return Err("Habit needs a 96 m field and at most 256 placements and 256 stamps".into());
        }
        for (i, st) in level.sculpt_stamps.iter().enumerate() {
            if st.center.iter().any(|a| a.abs() > WORLD_HALF)
                || !(0.001..=TERRAIN_WORLD_SIZE).contains(&st.radius)
                || st.delta_y.abs() > TERRAIN_WORLD_SIZE
            {
                return Err(format!("Habit terrain stamp {i} outside field or brush limits"));
            }
        }
        let mut ids = std::collections::BTreeSet::new();
        let mut spawn = None;
        for e in &level.entities {
            if e.id == 0 || !ids.insert(e.id) {
                return Err(format!("invalid or duplicate Habit entity ID {}", e.id));
            }
            if e.pos[0].abs() > WORLD_HALF - 2.0 || e.pos[2].abs() > WORLD_HALF - 2.0
                || e.pos[1] != 0.0 || e.speed != 0.0 || (e.kind != Prop && e.yaw != 0.0)
            {
                return Err(format!("invalid ground placement for Habit entity {}", e.id));
            }
            match e.kind {
                PlayerSpawn => {
                    if spawn.replace(e.pos).is_some() {
                        return Err("multiple Habit spawns".into());
                    }
                }
                PatrolDrone => return Err("Habit only accepts spawn, crystal and prop".into()),
                _ => {}
            }
        }
        if spawn != Some(level.player_spawn) || !level.entities.iter().any(|e| e.kind == Crystal) {
            return Err("Habit requires one matching spawn and at least one crystal".into());
        }
        Ok(())
    }

    /// Authored Habit sessions use a flat sculptable field with only the placed
    /// objects. A missing or inaccessible objective never launches the demo.
    pub fn from_habit(level: &PlayableLevel) -> Result<Self, String> {
        Self::validate_habit(level)?;
        let game = Self::build(Some(level), false, true, PlayConfig::default());
        let start = world_to_cell(game.player_pos[0], game.player_pos[2]);
        for e in level.entities.iter().filter(|e| e.kind == LevelEntityKind::Crystal) {
            if game.world.nav.astar_path(start, world_to_cell(e.pos[0], e.pos[2])).is_none() {
                return Err(format!("no walkable path from spawn to crystal {} ({})", e.id, e.name));
            }
        }
        Ok(game)
    }

    fn build(
        level: Option<&PlayableLevel>,
        corrupt_mode: bool,
        habit: bool,
        config: PlayConfig,
    ) -> Self {
        let biome_theme = match level {
            Some(level) if habit => BiomeTheme::from_biome(level.biome),
            Some(level) => BiomeTheme::from_level(level),
            None => BiomeTheme::default(),
        };
        let (dag, gi_grid, terrain_heights, terrain_world_size_x, terrain_world_size_z) =
            build_level_scene(level, &biome_theme, habit);

        let cut_config = CutConfig {
            target_err_px: 1.5,
            sw_threshold_px: 8.0,
            voxel_crossover_px: 1.8,
            subpixel_cull_px: 0.45,
        };

        let mut live_doc = LiveDocument::new();
        let mut asset_ids = BTreeMap::new();
        let asset_specs = [
            ("terrain/alpine_64x64.mesh", AssetKind::Mesh, b"terrain_64x64".as_slice()),
            ("foliage/canopy_forest.mesh", AssetKind::Mesh, b"canopy_20_77".as_slice()),
            ("actors/runner.mesh", AssetKind::Mesh, b"runner_rig_v1".as_slice()),
            ("actors/crystal.mesh", AssetKind::Mesh, b"crystal_oct_v1".as_slice()),
            ("actors/patrol_drone.mesh", AssetKind::Mesh, b"drone_mk2_v1".as_slice()),
            ("materials/runner_armor.mat", AssetKind::Material, b"cobalt_pbr".as_slice()),
        ];
        if !habit {
            for (uri, kind, payload) in asset_specs {
                let aid = live_doc
                    .db
                    .upsert(uri, kind, payload.to_vec(), BTreeMap::new());
                asset_ids.insert(uri.to_string(), aid);
            }
        }
        let asset_count = asset_ids.len();

        let mut game = Self {
            world: GameRuntime::new(NavGrid::new(NAV_SIZE, NAV_SIZE, NAV_CELL_M)),
            solved_box: None,
            live_doc,
            runner_slot: material::RunnerSlot::default(),
            asset_ids,
            asset_count,
            core_copies: 0,
            dag,
            gi_grid,
            cut_config,
            last_cut: CutSelection::default(),
            terrain_heights,
            terrain_world_size_x,
            terrain_world_size_z,
            player_entity_id: 0,
            player_pos: [0.0; 3],
            player_vel: [0.0; 3],
            player_yaw: 0.0,
            cam_yaw: 0.0,
            cam_pitch: 0.24,
            cam_eye: [0.0, 10.0, 10.0],
            grounded: true,
            health: 100,
            invuln_timer: 0.0,
            dist_moved: 0.0,
            elapsed_secs: 0.0,
            run_phase: 0.0,
            crystals: Vec::new(),
            drones: Vec::new(),
            props: Vec::new(),
            biome_theme,
            audio: GameAudioEngine::new(),
            audio_muted: false,
            combo: 0,
            stamina: 100.0,
            vfx_bursts: Vec::new(),
            hot_reload_toast: None,
            authored_level: level.cloned(),
            campaign_levels: Vec::new(),
            campaign_index: 0,
            corrupt_mode,
            combo_timer: 0.0,
            footstep_phase_accum: 0.0,
            drone_alert_cooldowns: Vec::new(),
            mission_completed_at: None,
            habit,
            scene_id: next_scene_id(),
            contact_shadows: true,
            hot_reload_toast_timer: 0.0,
            sim_tick: 0,
            cam_pivot: [0.0; 3],
            cam_arm_frac: 1.0,
            cam_lift_y: 0.0,
            depth_buf: vec![0.0; GAME_WIDTH * GAME_HEIGHT],
            config,
            // Placeholder until `reset` builds the world for the level terrain.
            physics: Box::new(KinematicFallback::new(Self::physics_settings())),
            player_body: BodyId::default(),
        };
        game.reset();
        game
    }

    /// Constructs a multi-stage campaign game seeded from `levels`.
    pub fn from_campaign(levels: Vec<PlayableLevel>, corrupt_mode: bool) -> Self {
        let mut game = Self::from_level(levels.first(), corrupt_mode);
        game.campaign_levels = levels;
        game.campaign_index = 0;
        if let Some(first) = game.campaign_levels.first() {
            game.hot_reload_toast = Some(format!(
                "STAGE 1/{}: {}",
                game.campaign_levels.len(),
                first.name.to_ascii_uppercase()
            ));
            game.hot_reload_toast_timer = 3.0;
        }
        game
    }

    /// Advances to the next campaign stage when multiple stages are loaded.
    pub fn advance_campaign_level(&mut self) -> bool {
        if self.campaign_levels.len() <= 1 {
            return false;
        }
        self.campaign_index = (self.campaign_index + 1) % self.campaign_levels.len();
        let next_lvl = self.campaign_levels[self.campaign_index].clone();
        self.reload_level(&next_lvl);
        self.hot_reload_toast = Some(format!(
            "STAGE {}/{}: {}",
            self.campaign_index + 1,
            self.campaign_levels.len(),
            next_lvl.name.to_ascii_uppercase()
        ));
        self.hot_reload_toast_timer = 3.5;
        true
    }

    /// Hot-reloads a `PlayableLevel` into the active game session, rebuilding terrain/DAG/GI
    /// and resetting entities while preserving the host window.
    /// This selects legacy BSLEVEL behavior. Restart a Habit project through its editor instead.
    pub fn reload_level(&mut self, level: &PlayableLevel) {
        self.biome_theme = BiomeTheme::from_level(level);
        self.habit = false;
        let (dag, gi_grid, terrain_heights, terrain_world_size_x, terrain_world_size_z) =
            build_level_scene(Some(level), &self.biome_theme, false);
        self.dag = dag;
        self.gi_grid = gi_grid;
        self.terrain_heights = terrain_heights;
        self.scene_id = next_scene_id();
        self.terrain_world_size_x = terrain_world_size_x;
        self.terrain_world_size_z = terrain_world_size_z;
        self.authored_level = Some(level.clone());
        self.reset();
        self.hot_reload_toast = Some(format!("RELOADED: {}", level.name.to_ascii_uppercase()));
        self.hot_reload_toast_timer = 3.5;
    }

    pub fn reset(&mut self) {
        let mut nav = NavGrid::new(NAV_SIZE, NAV_SIZE, NAV_CELL_M);
        for r in 0..NAV_SIZE {
            for c in 0..NAV_SIZE {
                let [wx, wz] = cell_to_world(c, r);
                let h = self.terrain_height_at(wx, wz);
                let n = self.terrain_normal_at(wx, wz);
                if h > 8.0 || n[1] < 0.85 {
                    nav.set_blocked(c, r, true);
                }
            }
        }

        let default_crystals: Vec<[f32; 2]> = vec![
            [5.2, 3.6],
            [16.0, 11.5],
            [-14.5, 15.0],
            [24.0, -9.5],
            [-21.5, -13.5],
            [6.5, -26.5],
            [-30.0, 3.5],
            [31.5, 22.0],
        ];
        // Laid out for the standard square, so shrink the layout with the ground.
        let default_crystals: Vec<[f32; 2]> = default_crystals
            .into_iter()
            .map(|[x, z]| {
                [
                    x * (self.terrain_world_size_x / TERRAIN_WORLD_SIZE),
                    z * (self.terrain_world_size_z / TERRAIN_WORLD_SIZE),
                ]
            })
            .collect();

        let default_loops: Vec<(Vec<(usize, usize)>, f32)> = vec![
            (vec![(11, 19), (14, 24), (9, 25), (8, 20)], 5.6),
            (vec![(21, 11), (25, 14), (24, 9), (20, 10)], 6.2),
            (vec![(10, 9), (14, 10), (13, 6), (8, 7)], 5.9),
            (vec![(21, 20), (26, 22), (24, 26), (19, 24)], 6.5),
        ];

        let clamp_edge = |val: f32, size: f32| {
            let half = size * 0.5;
            let lo = -half + 2.0;
            let hi = half - 2.0;
            if lo <= hi { val.clamp(lo, hi) } else { 0.0 }
        };
        let (spawn_xz, crystal_xz, mut drone_specs, prop_specs) = if let Some(ref lvl) = self.authored_level {
            let sx = clamp_edge(lvl.player_spawn[0], self.terrain_world_size_x);
            let sz = clamp_edge(lvl.player_spawn[2], self.terrain_world_size_z);
            let mut crystals: Vec<[f32; 2]> = lvl
                .entities
                .iter()
                .filter(|e| e.kind == LevelEntityKind::Crystal)
                .map(|e| [e.pos[0], e.pos[2]])
                .collect();
            if !self.habit && crystals.is_empty() {
                crystals = default_crystals.clone();
            }
            let mut drones: Vec<(Vec<(usize, usize)>, f32)> = lvl
                .entities
                .iter()
                .filter(|e| e.kind == LevelEntityKind::PatrolDrone)
                .map(|e| {
                    let (cx, cz) = world_to_cell(e.pos[0], e.pos[2]);
                    let lo_x = cx.saturating_sub(2).max(1);
                    let hi_x = (cx + 2).min(NAV_SIZE - 2);
                    let lo_z = cz.saturating_sub(2).max(1);
                    let hi_z = (cz + 2).min(NAV_SIZE - 2);
                    let wps = vec![(cx, cz), (hi_x, lo_z), (hi_x, hi_z), (lo_x, hi_z)];
                    (wps, e.speed.max(3.5))
                })
                .collect();
            if !self.habit && drones.is_empty() {
                drones = default_loops.clone();
            }
            let props: Vec<(u64, String, [f32; 3], f32)> = lvl
                .entities
                .iter()
                .filter(|e| e.kind == LevelEntityKind::Prop)
                .map(|e| (e.id, e.name.clone(), e.pos, e.yaw))
                .collect();
            ([sx, sz], crystals, drones, props)
        } else {
            ([0.0, 0.0], default_crystals, default_loops, Vec::new())
        };

        // Patrols turn back at the edge of the ground.
        for waypoint in drone_specs.iter_mut().flat_map(|(waypoints, _)| waypoints) {
            let [x, z] = cell_to_world(waypoint.0, waypoint.1);
            *waypoint = world_to_cell(
                clamp_edge(x, self.terrain_world_size_x),
                clamp_edge(z, self.terrain_world_size_z),
            );
        }

        let (prop_radius_default, prop_height_default) = prop_dimensions(self.biome_theme.prop_kind);

        // Demo layouts can carve paths. Authored Habit levels must stand on their own.
        if !self.habit {
            unblock_pad(&mut nav, world_to_cell(spawn_xz[0], spawn_xz[1]));
            for &[cx, cz] in &crystal_xz {
                unblock_pad(&mut nav, world_to_cell(cx, cz));
            }
        }
        for (loop_wps, _) in &drone_specs {
            for &wp in loop_wps {
                unblock_pad(&mut nav, wp);
            }
        }
        // Nothing walks where there is no ground.
        for (c, r) in (0..NAV_SIZE).flat_map(|r| (0..NAV_SIZE).map(move |c| (c, r))) {
            let [x, z] = cell_to_world(c, r);
            let off = |v: f32, size: f32| v.abs() >= (size + NAV_CELL_M as f32) * 0.5;
            if off(x, self.terrain_world_size_x) || off(z, self.terrain_world_size_z) {
                nav.set_blocked(c, r, true);
            }
        }

        // Block NavGrid cells occupied by solid LevelEntityKind::Prop obstacles.
        for &(_, _, pos, _) in &prop_specs {
            let (pc, pr) = world_to_cell(pos[0], pos[2]);
            nav.set_blocked(pc, pr, true);
            let cell_span = ((prop_radius_default + NAV_CELL_M as f32 * 0.45) / NAV_CELL_M as f32)
                .ceil() as isize;
            for dr in -cell_span..=cell_span {
                for dc in -cell_span..=cell_span {
                    let nc = pc as isize + dc;
                    let nr = pr as isize + dr;
                    if nc >= 0 && nr >= 0 && (nc as usize) < NAV_SIZE && (nr as usize) < NAV_SIZE {
                        let [wx, wz] = cell_to_world(nc as usize, nr as usize);
                        let dx = wx - pos[0];
                        let dz = wz - pos[2];
                        let block_r = prop_radius_default + NAV_CELL_M as f32 * 0.35;
                        if dx * dx + dz * dz <= block_r * block_r {
                            nav.set_blocked(nc as usize, nr as usize, true);
                        }
                    }
                }
            }
        }

        // Guarantee every drone patrol loop leg has a valid A* path (carving only if a ridge blocks it).
        for (loop_wps, _) in &drone_specs {
            for i in 0..loop_wps.len() {
                let a = loop_wps[i];
                let b = loop_wps[(i + 1) % loop_wps.len()];
                if nav.astar_path(a, b).is_none() {
                    carve_corridor(&mut nav, a, b);
                }
            }
        }

        self.world = GameRuntime::new(nav);
        self.solved_box = None;
        self.world
            .bind_live_document(&mut self.live_doc, "broadsword-game");

        let runner_aid = self.asset_ids.get("actors/runner.mesh").copied();
        let crystal_aid = self.asset_ids.get("actors/crystal.mesh").copied();
        let drone_aid = self.asset_ids.get("actors/patrol_drone.mesh").copied();

        let start_y = self.terrain_height_at(spawn_xz[0], spawn_xz[1]);
        self.player_pos = [spawn_xz[0], start_y, spawn_xz[1]];
        self.player_vel = [0.0, 0.0, 0.0];
        self.physics = self.new_physics();
        self.player_body = self.physics.spawn_dynamic_capsule(
            self.player_pos,
            PLAYER_CAPSULE_HALF_HEIGHT,
            PLAYER_RADIUS,
            PLAYER_MASS_KG,
        );
        let initial_yaw = crystal_xz.first().map_or(0.0, |c| {
            (c[0] - spawn_xz[0]).atan2(spawn_xz[1] - c[1])
        });
        self.player_yaw = initial_yaw;
        self.cam_yaw = initial_yaw;
        self.cam_pitch = 0.24;
        self.grounded = true;
        self.health = 100;
        self.invuln_timer = 0.0;
        self.dist_moved = 0.0;
        self.elapsed_secs = 0.0;
        self.run_phase = 0.0;
        self.audio.clear();
        self.combo = 0;
        self.combo_timer = 0.0;
        self.stamina = 100.0;
        self.vfx_bursts.clear();
        self.footstep_phase_accum = 0.0;
        self.mission_completed_at = None;
        self.hot_reload_toast = None;
        self.hot_reload_toast_timer = 0.0;
        self.sim_tick = 0;

        self.player_entity_id = self.world.spawn_entity(
            "runner_player",
            [spawn_xz[0] as f64, start_y as f64, spawn_xz[1] as f64],
            [0.0; 3],
            75.0,
            0.1,
            runner_aid,
        );

        self.crystals.clear();
        for (idx, &[cx, cz]) in crystal_xz.iter().enumerate() {
            let cy = self.terrain_height_at(cx, cz) + 1.05;
            let eid = self.world.spawn_entity(
                format!("crystal_{idx}"),
                [cx as f64, cy as f64, cz as f64],
                [0.0; 3],
                1_000_000.0,
                0.0,
                crystal_aid,
            );
            self.crystals.push(CrystalNode {
                id: idx,
                entity_id: eid,
                pos: [cx, cy, cz],
                collected: false,
            });
        }

        self.drones.clear();
        for (idx, (loop_wps, speed)) in drone_specs.iter().enumerate() {
            let start_cell = loop_wps[0];
            let [dx, dz] = cell_to_world(start_cell.0, start_cell.1);
            let dy = self.terrain_height_at(dx, dz) + 1.35;
            let eid = self.world.spawn_entity(
                format!("patrol_drone_{idx}"),
                [dx as f64, dy as f64, dz as f64],
                [0.0; 3],
                1_000_000.0,
                0.2,
                drone_aid,
            );
            let goal = loop_wps[1];
            let path = self.world.nav.astar_path(start_cell, goal).unwrap_or_default();
            let path_cursor = usize::from(path.len() > 1);
            self.drones.push(PatrolDrone {
                id: idx,
                entity_id: eid,
                pos: [dx, dy, dz],
                vel: [0.0; 3],
                yaw: 0.0,
                speed: *speed,
                waypoints: loop_wps.clone(),
                wp_idx: 1,
                path,
                path_cursor,
                steps_taken: 0,
                dist_moved: 0.0,
            });
        }

        self.props.clear();
        for (idx, (_, name, pos, yaw)) in prop_specs.into_iter().enumerate() {
            let py = self.terrain_height_at(pos[0], pos[2]);
            let eid = self.world.spawn_entity(
                name,
                [pos[0] as f64, py as f64, pos[2] as f64],
                [0.0; 3],
                1_000_000.0,
                0.1,
                None,
            );
            self.props.push(PropObstacle {
                id: idx,
                entity_id: eid,
                pos: [pos[0], py, pos[2]],
                radius: prop_radius_default,
                height: prop_height_default,
                yaw,
                kind: self.biome_theme.prop_kind,
            });
        }
        self.drone_alert_cooldowns = vec![0.0; self.drones.len()];

        self.world.sync_live_assets(&mut self.live_doc);
        let (sy_cam, cy_cam) = self.cam_yaw.sin_cos();
        self.audio.set_listener(self.player_pos, [cy_cam, 0.0, sy_cam]);
        self.reset_camera();
        let view = self.camera_view(GAME_WIDTH, GAME_HEIGHT);
        self.last_cut = self.dag.select_cut(&view, &self.cut_config);
    }

    pub fn score(&self) -> usize {
        self.crystals.iter().filter(|c| c.collected).count()
    }

    pub fn total_drone_steps(&self) -> u64 {
        self.drones.iter().map(|d| d.steps_taken).sum()
    }

    pub fn drones_moved_count(&self) -> usize {
        self.drones.iter().filter(|d| d.dist_moved > 0.25).count()
    }

    /// Exact barycentric heightfield lookup matching the active terrain grid.
    pub fn terrain_height_at(&self, x: f32, z: f32) -> f32 {
        sample_heights_at_extent(
            &self.terrain_heights,
            self.terrain_world_size_x,
            self.terrain_world_size_z,
            x,
            z,
        )
    }

    pub fn terrain_normal_at(&self, x: f32, z: f32) -> [f32; 3] {
        let eps = 0.6;
        let hl = self.terrain_height_at(x - eps, z);
        let hr = self.terrain_height_at(x + eps, z);
        let hd = self.terrain_height_at(x, z - eps);
        let hu = self.terrain_height_at(x, z + eps);
        norm3([hl - hr, 2.0 * eps, hd - hu], [0.0, 1.0, 0.0])
    }

    /// Generates real player movement input steering toward the nearest uncollected crystal.
    pub fn autoplay_input(&self) -> InputState {
        let mut input = InputState {
            sprint: true,
            ..InputState::default()
        };
        let target = self
            .crystals
            .iter()
            .filter(|c| !c.collected)
            .min_by(|a, b| {
                let da = dist_xz_sq(self.player_pos, a.pos);
                let db = dist_xz_sq(self.player_pos, b.pos);
                da.total_cmp(&db)
            });
        let Some(crystal) = target else {
            return input;
        };
        let dx = crystal.pos[0] - self.player_pos[0];
        let dz = crystal.pos[2] - self.player_pos[2];
        let len = (dx * dx + dz * dz).sqrt();
        if len < 0.05 {
            return input;
        }
        let dir_x = dx / len;
        let dir_z = dz / len;

        // Project world desired direction onto camera forward / right axes.
        let (sy, cy) = self.cam_yaw.sin_cos();
        let fwd = [sy, -cy];
        let right = [cy, sy];
        let f_dot = dir_x * fwd[0] + dir_z * fwd[1];
        let r_dot = dir_x * right[0] + dir_z * right[1];

        input.forward = f_dot > 0.25;
        input.backward = f_dot < -0.25;
        input.right = r_dot > 0.25;
        input.left = r_dot < -0.25;

        // Jump when climbing steep uphill terrain.
        if self.grounded {
            let ahead_y = self.terrain_height_at(
                self.player_pos[0] + dir_x * 1.4,
                self.player_pos[2] + dir_z * 1.4,
            );
            if ahead_y - self.player_pos[1] > 0.45 {
                input.jump = true;
            }
        }
        input
    }

    pub fn step(&mut self, input: &InputState, dt: f32) {
        if input.mute_toggled {
            self.audio_muted = !self.audio_muted;
        }
        if input.next_level_pressed && self.advance_campaign_level() {
            return;
        }
        if input.reset_pressed {
            self.reset();
            return;
        }
        self.sim_tick += 1;
        self.elapsed_secs += dt;
        if self.invuln_timer > 0.0 {
            self.invuln_timer = (self.invuln_timer - dt).max(0.0);
        }
        if self.combo_timer > 0.0 {
            self.combo_timer = (self.combo_timer - dt).max(0.0);
            if self.combo_timer == 0.0 {
                self.combo = 0;
            }
        }
        if self.hot_reload_toast_timer > 0.0 {
            self.hot_reload_toast_timer = (self.hot_reload_toast_timer - dt).max(0.0);
            if self.hot_reload_toast_timer == 0.0 {
                self.hot_reload_toast = None;
            }
        }
        self.audio.advance_tick(self.sim_tick);

        // Camera controls
        if input.cam_left {
            self.cam_yaw -= 1.8 * dt;
        }
        if input.cam_right {
            self.cam_yaw += 1.8 * dt;
        }
        self.cam_yaw += input.mouse_dx;
        self.cam_pitch = (self.cam_pitch + input.mouse_dy).clamp(-0.10, 0.72);

        // Player movement relative to camera yaw
        let (sy, cy) = self.cam_yaw.sin_cos();
        let cam_fwd = [sy, -cy];
        let cam_right = [cy, sy];
        self.audio.set_listener(self.player_pos, [cam_right[0], 0.0, cam_right[1]]);

        let mut move_x = 0.0_f32;
        let mut move_z = 0.0_f32;
        if input.forward {
            move_x += cam_fwd[0];
            move_z += cam_fwd[1];
        }
        if input.backward {
            move_x -= cam_fwd[0];
            move_z -= cam_fwd[1];
        }
        if input.right {
            move_x += cam_right[0];
            move_z += cam_right[1];
        }
        if input.left {
            move_x -= cam_right[0];
            move_z -= cam_right[1];
        }

        let was_grounded = self.grounded;
        let jumped = input.jump && self.grounded && self.health > 0;
        let cur_ground_n = self.terrain_normal_at(self.player_pos[0], self.player_pos[2]);

        let move_len = (move_x * move_x + move_z * move_z).sqrt();
        let sprinting = input.sprint && move_len > 1e-4 && self.stamina > 0.0 && self.health > 0;
        if sprinting {
            self.stamina = (self.stamina - 22.0 * dt).max(0.0);
        } else {
            self.stamina = (self.stamina + 18.0 * dt).min(100.0);
        }
        let max_speed = if sprinting {
            PLAYER_SPRINT_SPEED
        } else {
            PLAYER_WALK_SPEED
        };
        if move_len > 1e-4 && self.health > 0 {
            let nx = move_x / move_len;
            let nz = move_z / move_len;
            let blend = (14.0 * dt).min(1.0);
            self.player_vel[0] += (nx * max_speed - self.player_vel[0]) * blend;
            self.player_vel[2] += (nz * max_speed - self.player_vel[2]) * blend;
            let target_yaw = nx.atan2(-nz);
            self.player_yaw = lerp_angle(self.player_yaw, target_yaw, (12.0 * dt).min(1.0));
        } else if !was_grounded || cur_ground_n[1] >= 0.65 {
            let damp = (-12.0 * dt).exp();
            self.player_vel[0] *= damp;
            self.player_vel[2] *= damp;
        }

        if jumped {
            self.player_vel[1] = PLAYER_JUMP_VEL;
            self.grounded = false;
            self.audio.emit(self.sim_tick, GameAudioKind::PlayerJump, self.player_pos, 0.85);
            self.spawn_vfx_burst(self.player_pos, [0.86, 0.92, 1.0], 8, 4.2);
        }

        // Steep slope (ny < 0.65) downhill slide resistance unless jumping.
        if self.grounded && !jumped && cur_ground_n[1] < 0.65 {
            let slope_len =
                (cur_ground_n[0] * cur_ground_n[0] + cur_ground_n[2] * cur_ground_n[2])
                    .sqrt()
                    .max(1e-5);
            let dh_x = cur_ground_n[0] / slope_len;
            let dh_z = cur_ground_n[2] / slope_len;
            let steep = ((0.65 - cur_ground_n[1]) / 0.65).clamp(0.20, 1.0);
            let v_dot_dh = self.player_vel[0] * dh_x + self.player_vel[2] * dh_z;
            if v_dot_dh < 0.0 {
                let cancel = -v_dot_dh * (0.85 + 0.15 * steep);
                self.player_vel[0] += dh_x * cancel;
                self.player_vel[2] += dh_z * cancel;
            }
            let slide_accel = 26.0 * steep;
            self.player_vel[0] += dh_x * slide_accel * dt;
            self.player_vel[2] += dh_z * slide_accel * dt;
        }

        // Advance `GameRuntime` ECS fixed timestep and apply player terrain grounding.
        self.world.step_except(f64::from(dt), self.solved_box.map(|b| b.entity_id));

        let prev_x = self.player_pos[0];
        let prev_z = self.player_pos[2];

        // Gravity, world-edge clamp and terrain grounding run in the physics backend. A jump
        // already cleared `grounded`, so it carries `was_grounded && !jumped` for snapping.
        debug_assert_eq!(self.grounded, was_grounded && !jumped);
        self.physics.drive_body(
            self.player_body,
            BodyDrive {
                base: self.player_pos,
                linvel: self.player_vel,
                grounded: self.grounded,
            },
        );
        self.physics.step(dt);
        if let Some(body) = self.physics.body_state(self.player_body) {
            self.player_pos = body.base;
            self.player_vel = body.linvel;
            self.grounded = body.grounded;
        }

        // Circle-vs-cylinder horizontal collision resolution against solid PropObstacles.
        for prop in &self.props {
            if self.player_pos[1] + PLAYER_HEIGHT > prop.pos[1]
                && self.player_pos[1] < prop.pos[1] + prop.height
            {
                let dx = self.player_pos[0] - prop.pos[0];
                let dz = self.player_pos[2] - prop.pos[2];
                let min_dist = PLAYER_RADIUS + prop.radius;
                let d2 = dx * dx + dz * dz;
                if d2 < min_dist * min_dist {
                    let dist = d2.sqrt();
                    let (nx, nz) = if dist > 1e-5 {
                        (dx / dist, dz / dist)
                    } else {
                        (1.0, 0.0)
                    };
                    let clamp_axis = |v: f32, size: f32| {
                        let half = size * 0.5;
                        let lo = -half + 2.0;
                        let hi = half - 2.0;
                        if lo <= hi { v.clamp(lo, hi) } else { 0.0 }
                    };
                    self.player_pos[0] =
                        clamp_axis(prop.pos[0] + nx * min_dist, self.terrain_world_size_x);
                    self.player_pos[2] =
                        clamp_axis(prop.pos[2] + nz * min_dist, self.terrain_world_size_z);
                    let v_dot = self.player_vel[0] * nx + self.player_vel[2] * nz;
                    if v_dot < 0.0 {
                        self.player_vel[0] -= v_dot * nx;
                        self.player_vel[2] -= v_dot * nz;
                    }
                    if self.grounded {
                        self.player_pos[1] =
                            self.terrain_height_at(self.player_pos[0], self.player_pos[2]);
                    }
                }
            }
        }

        if self.habit {
            let (c, r) = world_to_cell(self.player_pos[0], self.player_pos[2]);
            if self.world.nav.is_blocked(c, r) {
                self.player_pos[0] = prev_x;
                self.player_pos[2] = prev_z;
                self.player_vel[0] = 0.0;
                self.player_vel[2] = 0.0;
                if self.grounded {
                    self.player_pos[1] = self.terrain_height_at(prev_x, prev_z);
                }
            }
        }
        let step_dx = self.player_pos[0] - prev_x;
        let step_dz = self.player_pos[2] - prev_z;
        let step_horiz = (step_dx * step_dx + step_dz * step_dz).sqrt();
        self.dist_moved += step_horiz;
        let horiz_speed = (self.player_vel[0].powi(2) + self.player_vel[2].powi(2)).sqrt();
        if self.grounded && horiz_speed > 0.5 {
            self.run_phase += horiz_speed * dt * 1.15;
            self.footstep_phase_accum += horiz_speed * dt * 1.15;
            if self.footstep_phase_accum >= std::f32::consts::PI {
                self.footstep_phase_accum -= std::f32::consts::PI;
                self.audio.emit(self.sim_tick, GameAudioKind::Footstep, self.player_pos, 0.45);
            }
        }

        if let Some(ent) = self.world.entities.get_mut(&self.player_entity_id) {
            ent.pos = [
                self.player_pos[0] as f64,
                self.player_pos[1] as f64,
                self.player_pos[2] as f64,
            ];
            ent.vel = [
                self.player_vel[0] as f64,
                self.player_vel[1] as f64,
                self.player_vel[2] as f64,
            ];
        }

        // Collect crystals
        let mut collected_positions = Vec::new();
        for crystal in &mut self.crystals {
            if !crystal.collected {
                let d2 = dist3_sq(self.player_pos, crystal.pos);
                if d2 <= CRYSTAL_COLLECT_RADIUS * CRYSTAL_COLLECT_RADIUS {
                    crystal.collected = true;
                    collected_positions.push(crystal.pos);
                }
            }
        }
        for c_pos in collected_positions {
            self.combo = self.combo.saturating_add(1);
            self.combo_timer = 5.0;
            self.audio.emit(self.sim_tick, GameAudioKind::CrystalPickup, c_pos, 1.0);
            self.spawn_vfx_burst(c_pos, [0.30, 0.96, 1.0], 14, 6.5);
        }
        if self.mission_completed_at.is_none()
            && !self.crystals.is_empty()
            && self.crystals.iter().all(|c| c.collected)
        {
            self.mission_completed_at = Some(self.elapsed_secs);
            self.audio
                .emit(self.sim_tick, GameAudioKind::MissionComplete, self.player_pos, 1.0);
        }

        // Update A* patrol drones
        self.step_drones(dt);

        // Step active VFX particle bursts
        self.step_vfx_bursts(dt);

        // Smooth chase camera with terrain occlusion avoidance and recovery
        self.step_camera(dt);
    }

    fn spawn_vfx_burst(&mut self, origin: [f32; 3], color: [f32; 3], count: usize, speed: f32) {
        if self.vfx_bursts.len() >= 32 {
            self.vfx_bursts.remove(0);
        }
        let seed = self.sim_tick.wrapping_mul(6364136223846793005).wrapping_add(1);
        self.vfx_bursts
            .push(VfxBurst::spawn(origin, color, count, speed, seed));
    }

    fn step_vfx_bursts(&mut self, dt: f32) {
        for burst in &mut self.vfx_bursts {
            for p in &mut burst.particles {
                p.age += dt;
                p.vel[1] += -14.0 * dt;
                p.pos[0] += p.vel[0] * dt;
                p.pos[1] += p.vel[1] * dt;
                p.pos[2] += p.vel[2] * dt;
            }
            burst.particles.retain(|p| p.age < p.life);
        }
        self.vfx_bursts.retain(|b| !b.particles.is_empty());
    }

    fn step_drones(&mut self, dt: f32) {
        let player_pos = self.player_pos;
        let player_cell = world_to_cell(player_pos[0], player_pos[2]);

        for i in 0..self.drones.len() {
            if i < self.drone_alert_cooldowns.len() && self.drone_alert_cooldowns[i] > 0.0 {
                self.drone_alert_cooldowns[i] = (self.drone_alert_cooldowns[i] - dt).max(0.0);
            }
            let drone_pos = self.drones[i].pos;
            let dist_to_player = dist_xz_sq(drone_pos, player_pos).sqrt();

            if dist_to_player < 13.0
                && self.health > 0
                && i < self.drone_alert_cooldowns.len()
                && self.drone_alert_cooldowns[i] <= 0.0
            {
                self.audio
                    .emit(self.sim_tick, GameAudioKind::DroneAlert, drone_pos, 0.8);
                self.drone_alert_cooldowns[i] = 2.5;
            }

            // Recompute A* path when exhausted or when chasing nearby player
            let need_new_path = self.drones[i].path.is_empty()
                || self.drones[i].path_cursor >= self.drones[i].path.len();
            if need_new_path {
                let cur_cell = world_to_cell(drone_pos[0], drone_pos[2]);
                let wp_idx = self.drones[i].wp_idx;
                let goal = if dist_to_player < 13.0 && self.health > 0 {
                    player_cell
                } else {
                    self.drones[i].waypoints[wp_idx]
                };
                if let Some(new_path) = self.world.nav.astar_path(cur_cell, goal) {
                    let cursor = usize::from(new_path.len() > 1);
                    self.drones[i].path = new_path;
                    self.drones[i].path_cursor = cursor;
                } else {
                    // Advance patrol waypoint if player cell happened to be temporarily unreachable
                    self.drones[i].wp_idx = (wp_idx + 1) % self.drones[i].waypoints.len();
                }
            }

            let target_cell = if self.drones[i].path_cursor < self.drones[i].path.len() {
                self.drones[i].path[self.drones[i].path_cursor]
            } else {
                self.drones[i].waypoints[self.drones[i].wp_idx]
            };
            let [tx, tz] = cell_to_world(target_cell.0, target_cell.1);
            let dx = tx - self.drones[i].pos[0];
            let dz = tz - self.drones[i].pos[2];
            let d = (dx * dx + dz * dz).sqrt();
            let speed = self.drones[i].speed;

            if d < 0.75 {
                self.drones[i].path_cursor += 1;
                self.drones[i].steps_taken += 1;
                if self.drones[i].path_cursor >= self.drones[i].path.len() {
                    self.drones[i].wp_idx =
                        (self.drones[i].wp_idx + 1) % self.drones[i].waypoints.len();
                }
            } else {
                let vx = (dx / d) * speed;
                let vz = (dz / d) * speed;
                let step = (speed * dt).min(d);
                let nx = self.drones[i].pos[0] + (dx / d) * step;
                let nz = self.drones[i].pos[2] + (dz / d) * step;
                let ny = self.terrain_height_at(nx, nz) + 1.35;
                self.drones[i].pos = [nx, ny, nz];
                self.drones[i].vel = [vx, 0.0, vz];
                self.drones[i].yaw = (dx / d).atan2(-(dz / d));
                self.drones[i].dist_moved += step;
                self.drones[i].steps_taken += 1;
            }

            let eid = self.drones[i].entity_id;
            let p = self.drones[i].pos;
            let v = self.drones[i].vel;
            if let Some(ent) = self.world.entities.get_mut(&eid) {
                ent.pos = [p[0] as f64, p[1] as f64, p[2] as f64];
                ent.vel = [v[0] as f64, v[1] as f64, v[2] as f64];
            }

            // Player collision check
            if self.invuln_timer <= 0.0 && self.health > 0 {
                let pdist2 = dist3_sq(self.player_pos, self.drones[i].pos);
                if pdist2 < 1.55 * 1.55 {
                    self.health = (self.health - 15).max(0);
                    self.invuln_timer = 1.2;
                    self.combo = 0;
                    self.combo_timer = 0.0;
                    self.audio
                        .emit(self.sim_tick, GameAudioKind::DamageHit, self.drones[i].pos, 1.0);
                    self.spawn_vfx_burst(self.player_pos, [1.0, 0.30, 0.22], 12, 5.8);
                }
            }
        }
    }

    fn camera_target(&self) -> [f32; 3] {
        [
            self.player_pos[0],
            self.player_pos[1] + CAM_TARGET_HEIGHT,
            self.player_pos[2],
        ]
    }

    fn desired_camera_from(&self, pivot: [f32; 3]) -> [f32; 3] {
        let (sy, cy) = self.cam_yaw.sin_cos();
        let (sp, cp) = self.cam_pitch.sin_cos();
        [
            pivot[0] - sy * cp * CAM_DEFAULT_DIST,
            pivot[1] + sp * CAM_DEFAULT_DIST + CAM_BASE_HEIGHT_OFFSET,
            pivot[2] + cy * cp * CAM_DEFAULT_DIST,
        ]
    }

    fn reset_camera(&mut self) {
        let target = self.camera_target();
        self.cam_pivot = target;
        let desired_eye = self.desired_camera_from(target);
        let (safe_frac, safe_lift) =
            self.resolve_camera_boom(self.player_pos, target, desired_eye);
        self.cam_arm_frac = safe_frac;
        self.cam_lift_y = safe_lift;
        let mut eye = point_on_camera_boom(target, desired_eye, safe_frac, safe_lift);
        let min_eye_y = self.terrain_height_at(eye[0], eye[2]) + CAM_EYE_CLEARANCE;
        if eye[1] < min_eye_y {
            eye[1] = min_eye_y;
        }
        self.cam_eye = eye;
    }

    fn terrain_footprint_height(&self, x: f32, z: f32, radius: f32) -> f32 {
        self.terrain_height_at(x, z)
            .max(self.terrain_height_at(x + radius, z))
            .max(self.terrain_height_at(x - radius, z))
            .max(self.terrain_height_at(x, z + radius))
            .max(self.terrain_height_at(x, z - radius))
    }

    /// Computes the minimum vertical lift at `eye` needed so both the camera eye
    /// (with near-plane terrain footprint) and the torso-to-eye sightline clear
    /// terrain heightfield occlusion. Returns `0.0` when completely unobstructed.
    fn camera_occlusion_lift_needed(&self, player_pos: [f32; 3], eye: [f32; 3]) -> f32 {
        let torso_y = player_pos[1] + CAM_TORSO_HEIGHT;
        let eye_ground =
            self.terrain_footprint_height(eye[0], eye[2], CAM_EYE_FOOTPRINT_RADIUS);
        let mut lift_needed = ((eye_ground + CAM_EYE_CLEARANCE) - eye[1]).max(0.0);

        let dx = eye[0] - player_pos[0];
        let dz = eye[2] - player_pos[2];
        let horiz_dist = dx.hypot(dz);

        for k in 1..CAM_RAY_SAMPLES {
            let u = k as f32 / CAM_RAY_SAMPLES as f32;
            if u * horiz_dist < 0.45 {
                continue;
            }
            let sx = player_pos[0] + dx * u;
            let sz = player_pos[2] + dz * u;
            let g = self.terrain_height_at(sx, sz);
            let ray_y = torso_y + (eye[1] - torso_y) * u;
            let req_clear =
                CAM_RAY_CLEARANCE + (CAM_EYE_CLEARANCE - CAM_RAY_CLEARANCE) * (u * u);
            let deficit = (g + req_clear) - ray_y;
            if deficit > 0.0 {
                lift_needed = lift_needed.max(deficit / u);
            }
        }
        lift_needed
    }

    /// Finds the farthest unobstructed boom fraction `frac in [CAM_MIN_FRAC, 1.0]`
    /// along `target -> desired_eye`, falling back to bounded vertical lift at
    /// `CAM_MIN_FRAC` when steep terrain rises closely behind the player.
    fn resolve_camera_boom(
        &self,
        player_pos: [f32; 3],
        target: [f32; 3],
        desired_eye: [f32; 3],
    ) -> (f32, f32) {
        if self.camera_occlusion_lift_needed(player_pos, desired_eye) <= 0.0 {
            return (1.0, 0.0);
        }

        let eye_min = point_on_camera_boom(target, desired_eye, CAM_MIN_FRAC, 0.0);
        let lift_min = self.camera_occlusion_lift_needed(player_pos, eye_min);
        if lift_min > 0.0 {
            return (
                CAM_MIN_FRAC,
                clamp_camera_lift(target, eye_min, lift_min),
            );
        }

        let mut lo = CAM_MIN_FRAC;
        let mut hi = 1.0_f32;
        for step in 1..=CAM_MARCH_STEPS {
            let t = CAM_MIN_FRAC
                + (1.0 - CAM_MIN_FRAC) * (step as f32 / CAM_MARCH_STEPS as f32);
            let candidate = point_on_camera_boom(target, desired_eye, t, 0.0);
            if self.camera_occlusion_lift_needed(player_pos, candidate) > 0.0 {
                hi = t;
                break;
            }
            lo = t;
        }
        for _ in 0..CAM_BINARY_ITERS {
            let mid = 0.5 * (lo + hi);
            let candidate = point_on_camera_boom(target, desired_eye, mid, 0.0);
            if self.camera_occlusion_lift_needed(player_pos, candidate) > 0.0 {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        (lo, 0.0)
    }

    fn step_camera(&mut self, dt: f32) {
        let safe_dt = if dt.is_finite() && dt > 0.0 { dt } else { 0.0 };
        let target = self.camera_target();

        // Smooth chase pivot with softer airborne vertical follow and bounded lag.
        let horiz_blend = 1.0 - (-CAM_FOLLOW_HORIZ_RATE * safe_dt).exp();
        let vert_rate = if self.grounded || target[1] < self.cam_pivot[1] - 1.2 {
            CAM_FOLLOW_VERT_GROUND_RATE
        } else {
            CAM_FOLLOW_VERT_AIR_RATE
        };
        let vert_blend = 1.0 - (-vert_rate * safe_dt).exp();

        self.cam_pivot[0] += (target[0] - self.cam_pivot[0]) * horiz_blend;
        self.cam_pivot[1] += (target[1] - self.cam_pivot[1]) * vert_blend;
        self.cam_pivot[2] += (target[2] - self.cam_pivot[2]) * horiz_blend;

        let lag_x = self.cam_pivot[0] - target[0];
        let lag_z = self.cam_pivot[2] - target[2];
        let lag_xz = lag_x.hypot(lag_z);
        if lag_xz > CAM_MAX_PIVOT_LAG_XZ {
            let s = CAM_MAX_PIVOT_LAG_XZ / lag_xz;
            self.cam_pivot[0] = target[0] + lag_x * s;
            self.cam_pivot[2] = target[2] + lag_z * s;
        }
        let lag_y =
            (self.cam_pivot[1] - target[1]).clamp(-CAM_MAX_PIVOT_LAG_Y, CAM_MAX_PIVOT_LAG_Y);
        self.cam_pivot[1] = target[1] + lag_y;

        let raw_eye = self.desired_camera_from(self.cam_pivot);
        let (safe_frac, safe_lift) = self.resolve_camera_boom(self.player_pos, target, raw_eye);

        // Asymmetric spring-arm smoothing: pull in quickly on occlusion, recover smoothly when clear.
        if safe_frac < self.cam_arm_frac {
            let probe_eye =
                point_on_camera_boom(target, raw_eye, self.cam_arm_frac, self.cam_lift_y);
            let probe_need = self.camera_occlusion_lift_needed(self.player_pos, probe_eye);
            let rate = if probe_need > 2.0 {
                CAM_FAST_PULL_IN_RATE
            } else {
                CAM_PULL_IN_RATE
            };
            let blend = 1.0 - (-rate * safe_dt).exp();
            self.cam_arm_frac += (safe_frac - self.cam_arm_frac) * blend;
            if self.cam_arm_frac - safe_frac < 1e-4 {
                self.cam_arm_frac = safe_frac;
            }
        } else {
            let blend = 1.0 - (-CAM_RECOVER_DIST_RATE * safe_dt).exp();
            self.cam_arm_frac += (safe_frac - self.cam_arm_frac) * blend;
            if safe_frac - self.cam_arm_frac < 1e-4 {
                self.cam_arm_frac = safe_frac;
            }
        }

        let mut base_eye = point_on_camera_boom(target, raw_eye, self.cam_arm_frac, 0.0);
        let raw_need_lift = self.camera_occlusion_lift_needed(self.player_pos, base_eye);
        let mut cur_need_lift = clamp_camera_lift(target, base_eye, raw_need_lift);
        if raw_need_lift > cur_need_lift + 1e-3 && self.cam_arm_frac > safe_frac {
            // Even max elevation cannot clear the obstacle at the lagging distance;
            // shorten straight to the resolved fraction so the player stays visible.
            self.cam_arm_frac = safe_frac;
            base_eye = point_on_camera_boom(target, raw_eye, self.cam_arm_frac, 0.0);
            let tight_need_lift = self.camera_occlusion_lift_needed(self.player_pos, base_eye);
            cur_need_lift = clamp_camera_lift(target, base_eye, tight_need_lift);
        }

        let target_lift = safe_lift.max(cur_need_lift);
        if target_lift > self.cam_lift_y {
            self.cam_lift_y = target_lift;
        } else {
            let blend = 1.0 - (-CAM_RECOVER_LIFT_RATE * safe_dt).exp();
            self.cam_lift_y += (target_lift - self.cam_lift_y) * blend;
            if self.cam_lift_y - target_lift < 1e-4 {
                self.cam_lift_y = target_lift;
            }
        }

        self.cam_lift_y = clamp_camera_lift(target, base_eye, self.cam_lift_y);
        if cur_need_lift > self.cam_lift_y {
            self.cam_lift_y = cur_need_lift;
        }

        let mut eye = [base_eye[0], base_eye[1] + self.cam_lift_y, base_eye[2]];
        let min_eye_y = self.terrain_height_at(eye[0], eye[2]) + CAM_EYE_CLEARANCE;
        if eye[1] < min_eye_y {
            eye[1] = min_eye_y;
        }
        self.cam_eye = eye;
    }

    pub fn camera_view(&self, w: usize, h: usize) -> CameraView {
        let target = self.camera_target();
        let forward = norm3(
            [
                target[0] - self.cam_eye[0],
                target[1] - self.cam_eye[1],
                target[2] - self.cam_eye[2],
            ],
            [0.0, -0.2, -1.0],
        );
        CameraView {
            eye: self.cam_eye,
            forward,
            fov_y_rad: 60.0_f32.to_radians(),
            viewport_w: w.max(1) as u32,
            viewport_h: h.max(1) as u32,
            enable_frustum: true,
            enable_backface: false,
        }
    }

    /// Z-buffered BGRA8 software renderer drawing sky, adaptive ClusterDag + VoxelGiGrid terrain/canopy,
    /// far-field VoxelBrickLod cubes, crystals, A* patrol drones, runner avatar, shadows, and 5x7 HUD.
    pub fn render_frame(&mut self, buf: &mut [u8], w: usize, h: usize) {
        self.render_scene(buf, w, h, None, true);
    }

    fn render_scene(
        &mut self,
        buf: &mut [u8],
        w: usize,
        h: usize,
        armor: Option<&RunnerMaterial>,
        show_hud: bool,
    ) {
        if w == 0 || h == 0 || buf.len() < w * h * 4 {
            return;
        }
        if self.depth_buf.len() != w * h {
            self.depth_buf.resize(w * h, 0.0);
        }
        self.depth_buf.fill(0.0);

        let view = self.camera_view(w, h);
        self.last_cut = self.dag.select_cut(&view, &self.cut_config);
        let cam = CamBasis::from_camera(&view, w, h);
        let sun_dir = norm3([0.45, 0.85, 0.30], [0.0, 1.0, 0.0]);

        // 1. World-space atmosphere and sun
        let sky = sky::Sky::new(&self.biome_theme, sun_dir);

        // 2. Adaptive ClusterDag triangles (HW + SW cuts) lit with sun + VoxelGiGrid indirect irradiance
        let mut triangles = Vec::new();
        let mut proj_verts: Vec<[f32; 3]> = Vec::with_capacity(128);
        let mut vert_cols: Vec<[f32; 3]> = Vec::with_capacity(128);
        for &cid in self
            .last_cut
            .hw_clusters
            .iter()
            .chain(self.last_cut.sw_clusters.iter())
        {
            let c = &self.dag.clusters[cid];
            proj_verts.clear();
            vert_cols.clear();
            for vi in 0..c.verts_q.len() {
                let pos = c.decode_vertex_pos(vi);
                let norm = c.decode_vertex_normal(vi);
                let albedo = c.colors.get(vi).copied().unwrap_or([0.5, 0.5, 0.5]);
                let lit = shade_world_vertex(
                    pos,
                    norm,
                    albedo,
                    c.is_foliage,
                    &self.gi_grid,
                    sun_dir,
                    cam.eye,
                    self.biome_theme.sun_color,
                    &sky,
                );
                proj_verts.push(pos);
                vert_cols.push(lit);
            }
            for &[ia, ib, ic] in &c.tris {
                let (a, b, d) = (ia as usize, ib as usize, ic as usize);
                project_triangle(
                    &cam,
                    [proj_verts[a], proj_verts[b], proj_verts[d]],
                    [vert_cols[a], vert_cols[b], vert_cols[d]],
                    |tri| triangles.push(tri),
                );
            }
        }
        if !self.habit {
            groundcover::scatter(self, &cam, &mut triangles);
        }
        raster::draw_scene(&triangles, buf, &mut self.depth_buf, w, h);
        sky.render(buf, w, h, &cam, &self.depth_buf);

        // 3. Far-field VoxelBrickLod cubes
        for &bi in &self.last_cut.voxel_bricks {
            if let Some(brick) = self.dag.voxels.get(bi) {
                let r = brick.half_extent * 0.96;
                if r > 1e-3 {
                    let irr = self.gi_grid.sample_irradiance(brick.center, brick.mean_normal);
                    let col = [
                        (brick.mean_albedo[0] * (0.65 + irr[0] * 0.35)).clamp(0.0, 1.0),
                        (brick.mean_albedo[1] * (0.65 + irr[1] * 0.35)).clamp(0.0, 1.0),
                        (brick.mean_albedo[2] * (0.65 + irr[2] * 0.35)).clamp(0.0, 1.0),
                    ];
                    let col = sky.apply_haze(col, brick.center, cam.eye);
                    draw_box(
                        buf,
                        &mut self.depth_buf,
                        w,
                        h,
                        &cam,
                        brick.center,
                        [r, r, r],
                        0.0,
                        col,
                        sun_dir,
                    );
                }
            }
        }

        if let Some(b) = self.solved_box
            && let Some(e) = self.world.entities.get(&b.entity_id)
        {
            let center = e.pos.map(|v| v as f32);
            let corners = std::array::from_fn(|i| {
                let signs = [matches!(i % 4, 1 | 2), i % 4 >= 2, i >= 4];
                let mut point = center;
                for (positive, axis) in signs.into_iter().zip(b.half_axes) {
                    for (p, d) in point.iter_mut().zip(axis) {
                        *p += if positive { d } else { -d };
                    }
                }
                point
            });
            draw_box_faces(
                buf, &mut self.depth_buf, w, h, &cam, corners, b.half_axes.map(|a| norm3(a, [0., 1., 0.])),
                [0.98, 0.46, 0.09], sun_dir,
            );
        }

        // 4. Shade ground before drawing the actors and standalone HUD.
        if self.contact_shadows {
            self.shade_contacts(buf, w, h, &cam, sun_dir);
        } else {
            self.draw_reference_discs(buf, w, h, &cam);
        }

        // 5. Collectible crystals
        self.draw_crystals(buf, (w, h), &cam, sun_dir);

        // 6. Armored A* patrol drones + A* target glow
        for drone in &self.drones {
            let hover = (self.elapsed_secs * 4.2 + drone.id as f32 * 1.4).sin() * 0.12;
            let dc = [drone.pos[0], drone.pos[1] + hover, drone.pos[2]];
            // Armored main hull
            draw_box(
                buf,
                &mut self.depth_buf,
                w,
                h,
                &cam,
                dc,
                [0.65, 0.30, 0.72],
                drone.yaw,
                [0.22, 0.25, 0.30],
                sun_dir,
            );
            // Side wing fins
            let (sy, cy) = drone.yaw.sin_cos();
            let wing_off = [cy * 0.82, 0.0, sy * 0.82];
            draw_box(
                buf,
                &mut self.depth_buf,
                w,
                h,
                &cam,
                [dc[0] + wing_off[0], dc[1] + 0.05, dc[2] + wing_off[2]],
                [0.28, 0.08, 0.42],
                drone.yaw,
                [0.68, 0.20, 0.22],
                sun_dir,
            );
            draw_box(
                buf,
                &mut self.depth_buf,
                w,
                h,
                &cam,
                [dc[0] - wing_off[0], dc[1] + 0.05, dc[2] - wing_off[2]],
                [0.28, 0.08, 0.42],
                drone.yaw,
                [0.68, 0.20, 0.22],
                sun_dir,
            );
            // Glowing sensor eye
            let eye_c = [dc[0] + sy * 0.62, dc[1] + 0.04, dc[2] - cy * 0.62];
            draw_octahedron(
                buf,
                &mut self.depth_buf,
                w,
                h,
                &cam,
                eye_c,
                0.24,
                0.22,
                self.elapsed_secs * 3.0,
                [1.0, 0.28, 0.18],
                [1.0, 0.72, 0.35],
                sun_dir,
            );

            // A* target waypoint glow marker
            if let Some(&(tc, tr)) = drone.path.get(drone.path_cursor) {
                let [wx, wz] = cell_to_world(tc, tr);
                let wy = self.terrain_height_at(wx, wz) + 0.45;
                draw_octahedron(
                    buf,
                    &mut self.depth_buf,
                    w,
                    h,
                    &cam,
                    [wx, wy, wz],
                    0.24,
                    0.35,
                    self.elapsed_secs * 4.5,
                    [1.0, 0.42, 0.16],
                    [1.0, 0.85, 0.35],
                    sun_dir,
                );
            }
        }

        // 7. Stylized runner avatar
        self.render_runner_avatar(buf, w, h, &cam, sun_dir, armor);

        // 7b. Active VFX particle bursts
        for burst in &self.vfx_bursts {
            for p in &burst.particles {
                let fade = (1.0 - p.age / p.life.max(1e-3)).clamp(0.0, 1.0);
                let sz = p.size * (0.4 + 0.6 * fade);
                let col = [
                    (p.color[0] * (0.5 + 0.5 * fade)).clamp(0.0, 1.0),
                    (p.color[1] * (0.5 + 0.5 * fade)).clamp(0.0, 1.0),
                    (p.color[2] * (0.5 + 0.5 * fade)).clamp(0.0, 1.0),
                ];
                draw_octahedron(
                    buf,
                    &mut self.depth_buf,
                    w,
                    h,
                    &cam,
                    p.pos,
                    sz,
                    sz * 1.4,
                    self.elapsed_secs * 6.0,
                    col,
                    [1.0, 1.0, 0.95],
                    sun_dir,
                );
            }
        }

        // 7c. Halos last, so the finished depth buffer hides them behind actors
        self.draw_crystal_halos(buf, (w, h), &cam);

        // 8. Crisp 5x7 bitmap HUD
        if show_hud {
            self.render_hud(buf, w, h);
        }
    }

    fn draw_crystals(
        &mut self,
        buf: &mut [u8],
        (w, h): (usize, usize),
        cam: &CamBasis,
        sun_dir: [f32; 3],
    ) {
        for crystal in self.crystals.iter().filter(|c| !c.collected) {
            let [x, y, z] = crystal.pos;
            let center = [x, y + jewel::bob(self.elapsed_secs, crystal.id), z];
            if !self.habit {
                let spin = self.elapsed_secs * 1.5 + crystal.id as f32 * 0.7;
                jewel::draw(buf, &mut self.depth_buf, (w, h), cam, center, spin, sun_dir);
                continue;
            }
            // Habit levels keep the reference octahedron and its beacon spire.
            let spin = self.elapsed_secs * 2.4 + crystal.id as f32 * 0.7;
            draw_octahedron(
                buf,
                &mut self.depth_buf,
                w,
                h,
                cam,
                center,
                0.62,
                1.05,
                spin,
                [0.24, 0.92, 1.0],
                [0.95, 0.98, 0.55],
                sun_dir,
            );
            draw_octahedron(
                buf,
                &mut self.depth_buf,
                w,
                h,
                cam,
                [center[0], center[1] + 1.8, center[2]],
                0.16,
                0.75,
                -spin * 1.5,
                [0.40, 0.96, 1.0],
                [0.95, 1.0, 0.85],
                sun_dir,
            );
        }
    }

    fn draw_crystal_halos(&self, buf: &mut [u8], size: (usize, usize), cam: &CamBasis) {
        if self.habit {
            return;
        }
        for crystal in self.crystals.iter().filter(|c| !c.collected) {
            let [x, y, z] = crystal.pos;
            let center = [x, y + jewel::bob(self.elapsed_secs, crystal.id), z];
            let phase = self.elapsed_secs * 2.2 + crystal.id as f32 * 1.3;
            jewel::draw_halo(buf, &self.depth_buf, size, cam, center, phase);
        }
    }

    fn draw_reference_discs(&mut self, buf: &mut [u8], w: usize, h: usize, cam: &CamBasis) {
        // Reference path used for legacy scenes and direct comparisons.
        let player_ground = self.terrain_height_at(self.player_pos[0], self.player_pos[2]);
        let player_height_above = (self.player_pos[1] - player_ground).max(0.0);
        let p_shadow_r = (0.72 - player_height_above * 0.08).clamp(0.28, 0.72);
        draw_shadow_disc(
            buf,
            &mut self.depth_buf,
            w,
            h,
            cam,
            [self.player_pos[0], player_ground + 0.06, self.player_pos[2]],
            p_shadow_r,
        );

        for crystal in &self.crystals {
            if !crystal.collected {
                let gy = self.terrain_height_at(crystal.pos[0], crystal.pos[2]);
                draw_shadow_disc(
                    buf,
                    &mut self.depth_buf,
                    w,
                    h,
                    cam,
                    [crystal.pos[0], gy + 0.06, crystal.pos[2]],
                    0.58,
                );
            }
        }
        for drone in &self.drones {
            let gy = self.terrain_height_at(drone.pos[0], drone.pos[2]);
            draw_shadow_disc(
                buf,
                &mut self.depth_buf,
                w,
                h,
                cam,
                [drone.pos[0], gy + 0.06, drone.pos[2]],
                0.78,
            );
        }
    }
}

/// Builds the built-in 3-stage campaign (`Alpine`, `Forest`, `Volcanic`) with DEM heightfields,
/// sculpted launch ramps, biome props, patrol drones, and crystals.
pub fn builtin_campaign_levels() -> Vec<PlayableLevel> {
    let specs: [(&str, &str, LevelBiome, f32, u64, usize); 3] = [
        ("alpine_arena", "alpine_ridge", LevelBiome::Alpine, 9.0, 42, 4),
        ("redwood_canopy", "river_canyon", LevelBiome::Forest, 10.5, 108, 5),
        ("volcanic_caldera", "volcanic_caldera", LevelBiome::Volcanic, 12.0, 303, 6),
    ];

    let mut stages = Vec::with_capacity(specs.len());
    for (stage_idx, (name, dem_preset, biome, elev_scale, seed, crystal_count)) in
        specs.into_iter().enumerate()
    {
        let mut lvl = generate_synthetic_dem_ascii(dem_preset, 33, seed)
            .ok()
            .and_then(|asc| PlayableLevel::from_esri_ascii_dem(name, &asc, 96.0, elev_scale).ok())
            .unwrap_or_else(|| PlayableLevel::new(name));
        lvl.biome = biome;
        lvl.terrain_world_size = TERRAIN_WORLD_SIZE;
        lvl.terrain_height_scale = elev_scale;
        lvl.player_spawn = [0.0, 0.0, 0.0];
        lvl.sculpt_stamps = vec![
            SculptStamp {
                center: [6.0, 0.0, 5.0],
                radius: 6.5,
                delta_y: 1.6,
            },
            SculptStamp {
                center: [-11.0, 0.0, -9.0],
                radius: 7.5,
                delta_y: 2.2,
            },
        ];

        let mut next_id = 1_u64;
        lvl.entities.push(LevelEntity {
            id: next_id,
            name: "spawn".to_string(),
            kind: LevelEntityKind::PlayerSpawn,
            pos: [0.0, 0.0, 0.0],
            yaw: 0.0,
            speed: 0.0,
        });
        next_id += 1;

        let crystal_coords: [[f32; 2]; 6] = [
            [5.0, 4.0],
            [14.5, 10.0],
            [-13.0, 12.5],
            [18.0, -10.5],
            [-17.5, -12.0],
            [4.5, -20.0],
        ];
        for (i, [cx, cz]) in crystal_coords.into_iter().take(crystal_count).enumerate() {
            lvl.entities.push(LevelEntity {
                id: next_id,
                name: format!("crystal_{}", i + 1),
                kind: LevelEntityKind::Crystal,
                pos: [cx, 0.0, cz],
                yaw: 0.0,
                speed: 0.0,
            });
            next_id += 1;
        }

        let drone_coords: [([f32; 2], f32); 3] = [
            ([-16.0, 14.0], 5.6),
            ([18.0, -14.0], 6.1),
            ([12.0, 19.0], 6.4),
        ];
        let drone_n = if stage_idx == 0 { 2 } else { 3 };
        for (i, ([dx, dz], spd)) in drone_coords.into_iter().take(drone_n).enumerate() {
            lvl.entities.push(LevelEntity {
                id: next_id,
                name: format!("drone_{}", i + 1),
                kind: LevelEntityKind::PatrolDrone,
                pos: [dx, 0.0, dz],
                yaw: 0.0,
                speed: spd,
            });
            next_id += 1;
        }

        let prop_coords: [([f32; 2], f32); 6] = [
            ([-8.5, 9.5], 0.3),
            ([11.5, -6.5], 1.1),
            ([-15.0, -4.5], 2.0),
            ([8.5, 15.0], 0.8),
            ([-4.0, -16.0], 1.7),
            ([21.0, 6.0], 2.6),
        ];
        let prop_n = if stage_idx == 0 { 4 } else { 6 };
        for (i, ([px, pz], yaw)) in prop_coords.into_iter().take(prop_n).enumerate() {
            lvl.entities.push(LevelEntity {
                id: next_id,
                name: format!("prop_{}", i + 1),
                kind: LevelEntityKind::Prop,
                pos: [px, 0.0, pz],
                yaw,
                speed: 0.0,
            });
            next_id += 1;
        }
        stages.push(lvl);
    }
    stages
}

/// Launches the live visible `1280 x 720` `"Broadsword Game"` interactive desktop window.
pub fn run_interactive() -> Result<(), String> {
    run_interactive_campaign(RendererChoice::Auto)
}

/// Launches the live interactive 3-stage campaign desktop window (`Alpine` -> `Forest` -> `Volcanic`).
pub fn run_interactive_campaign(renderer: RendererChoice) -> Result<(), String> {
    let levels = builtin_campaign_levels();
    run_interactive_game(PlayableGame::from_campaign(levels, false), None, renderer)
}

/// Launches the live visible `1280 x 720` interactive game window loaded from an optional `.bslevel`.
pub fn run_interactive_with_level(
    level: Option<&PlayableLevel>,
    renderer: RendererChoice,
) -> Result<(), String> {
    run_interactive_game(PlayableGame::from_level(level, false), None, renderer)
}

/// Launches the live visible `1280 x 720` interactive game window watching a `.bslevel` path for live hot-reload.
pub fn run_interactive_with_level_path(
    level_path: &Path,
    renderer: RendererChoice,
) -> Result<(), String> {
    let loaded = PlayableLevel::load_from_path(level_path).map_err(|e| e.to_string())?;
    run_interactive_game(PlayableGame::from_level(Some(&loaded), false), Some(level_path), renderer)
}

fn run_interactive_game(
    mut game: PlayableGame,
    watch_path: Option<&Path>,
    renderer: RendererChoice,
) -> Result<(), String> {
    // A step may start this early, so that vsync jitter around 60 Hz never skips or doubles one.
    const DUE: f32 = FIXED_DT * 0.9;
    let mut display = gpu::display::Display::open(renderer)?;
    let mut audio_out = crate::GameAudioOut::try_open(44_100, 2).ok();
    let mut prev = Instant::now();
    let mut accum = 0.0_f32;
    let mut last_poll = Instant::now();
    let mut last_mtime = watch_path
        .and_then(|p| std::fs::metadata(p).ok())
        .and_then(|m| m.modified().ok());

    while display.window.poll_events() {
        if let Some(p) = watch_path
            && last_poll.elapsed() >= Duration::from_millis(500)
        {
            last_poll = Instant::now();
            if let Ok(meta) = std::fs::metadata(p)
                && let Ok(mtime) = meta.modified()
                && last_mtime.is_none_or(|prev_t| mtime > prev_t)
                && let Ok(updated) = PlayableLevel::load_from_path(p)
            {
                last_mtime = Some(mtime);
                game.reload_level(&updated);
            }
        }

        let now = Instant::now();
        let frame_dt = (now - prev).as_secs_f32().min(0.1);
        prev = now;
        accum += frame_dt;

        if accum < DUE {
            // Nothing has moved since the last image.
            std::thread::sleep(Duration::from_secs_f32(DUE - accum));
            continue;
        }

        while accum >= DUE {
            let input = display.window.take_tick_input();
            game.step(&input, FIXED_DT);
            if !game.audio_muted
                && let Some(ref mut ao) = audio_out
            {
                let pcm = game.audio.mix_pcm16_block(44_100, 735);
                let _ = ao.write_pcm16(&pcm);
            }
            accum -= FIXED_DT;
        }

        display.present(&mut game)?;
    }
    Ok(())
}

/// Runs an off-screen Win32 autoplay smoke session for `frames` ticks and verifies gameplay & rendering invariants.
pub fn run_game_smoke_session(frames: usize, corrupt: bool) -> Result<GameSmokeReport, String> {
    run_game_smoke_session_with_level(frames, corrupt, None)
}

/// Runs an off-screen Win32 autoplay smoke session over the built-in 3-stage campaign.
pub fn run_game_smoke_campaign(frames: usize, corrupt: bool) -> Result<GameSmokeReport, String> {
    if frames == 0 {
        return Err("smoke session requires frames >= 1".to_string());
    }
    let levels = builtin_campaign_levels();
    run_smoke_on_game(PlayableGame::from_campaign(levels, corrupt), frames)
}

/// Runs an off-screen Win32 autoplay smoke session over an optional `.bslevel` scene.
pub fn run_game_smoke_session_with_level(
    frames: usize,
    corrupt: bool,
    level: Option<&PlayableLevel>,
) -> Result<GameSmokeReport, String> {
    if frames == 0 {
        return Err("smoke session requires frames >= 1".to_string());
    }
    run_smoke_on_game(PlayableGame::from_level(level, corrupt), frames)
}

fn run_smoke_on_game(mut game: PlayableGame, frames: usize) -> Result<GameSmokeReport, String> {
    if game.corrupt_mode {
        // Tamper portable state bundle checksum to verify fail-closed integrity gate.
        let mut bundle = game.world.pack_portable_bundle();
        if let Some(first) = bundle.first_mut() {
            *first ^= 0xFF;
        }
        GameRuntime::unpack_portable_bundle(&bundle)
            .map_err(|e| format!("corrupt simulation rejected cleanly: {e}"))?;
        return Err("corrupt simulation unexpectedly passed integrity check".to_string());
    }

    let mut win = Win32GameWindow::open(
        "Broadsword Game Smoke",
        GAME_WIDTH,
        GAME_HEIGHT,
        Placement::OffScreen,
    )?;
    let mut buf = vec![0_u8; GAME_WIDTH * GAME_HEIGHT * 4];
    let mut hashes = BTreeSet::new();

    for _ in 0..frames {
        let _ = win.pump();
        let ai_input = game.autoplay_input();
        game.step(&ai_input, FIXED_DT);
        game.render_frame(&mut buf, GAME_WIDTH, GAME_HEIGHT);
        win.present_bgra(&buf, GAME_WIDTH, GAME_HEIGHT)?;
        hashes.insert(fnv1a_64(&buf));
    }

    let score = game.score();
    let dist_moved = game.dist_moved;
    let distinct_hashes = hashes.len();
    let adaptive_tris = game.last_cut.active_tris;
    let voxel_bricks = game.last_cut.voxel_bricks.len();
    let drone_steps = game.total_drone_steps();
    let drones_moved = game.drones_moved_count();

    if dist_moved <= 3.0 {
        return Err(format!("player dist_moved {dist_moved:.2} <= 3.0"));
    }
    if score < 1 {
        return Err(format!("crystal score {score} < 1"));
    }
    if distinct_hashes < 10 {
        return Err(format!("distinct_hashes {distinct_hashes} < 10"));
    }
    if adaptive_tris == 0 {
        return Err("adaptive_tris == 0".to_string());
    }
    if drone_steps == 0 || drones_moved == 0 {
        return Err(format!(
            "drones did not move (drone_steps={drone_steps}, drones_moved={drones_moved})"
        ));
    }
    if game.core_copies != 0 {
        return Err(format!("core_copies {} != 0", game.core_copies));
    }

    Ok(GameSmokeReport {
        frames,
        score,
        total_crystals: game.crystals.len(),
        health: game.health,
        dist_moved,
        distinct_hashes,
        adaptive_tris,
        voxel_bricks,
        drone_steps,
        drones_moved,
        asset_count: game.asset_count,
        core_copies: game.core_copies,
        window_backend: win.backend_name(),
    })
}

fn prop_dimensions(kind: BiomePropKind) -> (f32, f32) {
    match kind {
        BiomePropKind::AlpinePine => (1.05, 6.5),
        BiomePropKind::RedwoodTrunkCanopy => (1.20, 12.5),
        BiomePropKind::BasaltPillar => (1.35, 4.2),
    }
}

fn sample_heights_at_extent(
    heights: &[f32],
    world_size_x: f32,
    world_size_z: f32,
    x: f32,
    z: f32,
) -> f32 {
    if world_size_x == world_size_z {
        sample_terrain_height(heights, TERRAIN_GRID_N, world_size_x, x, z)
    } else {
        sample_terrain_height_rect(heights, TERRAIN_GRID_N, world_size_x, world_size_z, x, z)
    }
}

fn next_scene_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The meshes a level is made of, before the CPU renderer clusters them.
struct LevelMeshes {
    /// Metres across the ground, along x and z.
    size: (f32, f32),
    terrain: SourceMesh,
    terrain_heights: Vec<f32>,
    props: SourceMesh,
    surroundings: Option<SourceMesh>,
}

fn level_meshes(level: Option<&PlayableLevel>, theme: &BiomeTheme, habit: bool) -> LevelMeshes {
    let (world_size_x, world_size_z) = match level {
        // Older levels name a size but always played on the standard square.
        Some(lvl) if !habit && lvl.heightfield.is_some() => match lvl.terrain_world_size_z {
            Some(size_z) => (lvl.terrain_world_size, size_z),
            None => (TERRAIN_WORLD_SIZE, TERRAIN_WORLD_SIZE),
        },
        _ => (TERRAIN_WORLD_SIZE, TERRAIN_WORLD_SIZE),
    };
    let mut terrain = if habit {
        let n = TERRAIN_GRID_N + 1;
        SourceMesh::from_heightfield(n, n, &vec![0.0; n * n], TERRAIN_WORLD_SIZE, TERRAIN_HEIGHT_SCALE)
            .expect("fixed flat Habit field")
    } else if let Some(lvl) = level
        && let Some(ref hf) = lvl.heightfield
    {
        let vx = TERRAIN_GRID_N + 1;
        let vz = TERRAIN_GRID_N + 1;
        let mut sampled = Vec::with_capacity(vx * vz);
        for iz in 0..vz {
            let nz = iz as f32 / TERRAIN_GRID_N as f32;
            for ix in 0..vx {
                let nx = ix as f32 / TERRAIN_GRID_N as f32;
                sampled.push(hf.sample_bilinear(nx, nz));
            }
        }
        SourceMesh::from_heightfield_rect(
            vx,
            vz,
            &sampled,
            world_size_x,
            world_size_z,
            lvl.terrain_height_scale.max(TERRAIN_HEIGHT_SCALE),
        )
        .expect("valid resampled level heightfield")
    } else {
        SourceMesh::terrain_grid(
            TERRAIN_GRID_N,
            TERRAIN_GRID_N,
            TERRAIN_WORLD_SIZE,
            TERRAIN_HEIGHT_SCALE,
        )
    };
    if let Some(lvl) = level {
        apply_sculpt_stamps(&mut terrain, &lvl.sculpt_stamps, world_size_x, world_size_z);
    }

    let terrain_heights: Vec<f32> = terrain.positions.iter().map(|p| p[1]).collect();

    if !habit {
        landscape::paint_terrain(&mut terrain, theme);
    } else if theme.biome != LevelBiome::Alpine && !terrain.positions.is_empty() {
        let min_h = terrain_heights.iter().copied().fold(f32::INFINITY, f32::min).min(0.0);
        let max_h = terrain_heights
            .iter()
            .copied()
            .fold(f32::NEG_INFINITY, f32::max);
        let span_h = (max_h - min_h).max(TERRAIN_HEIGHT_SCALE).max(1e-4);
        for i in 0..terrain.positions.len() {
            let elev = ((terrain.positions[i][1] - min_h) / span_h).clamp(0.0, 1.0);
            let slope = 1.0 - terrain.normals[i][1].clamp(0.0, 1.0);
            terrain.colors[i] = if elev > 0.72 && slope < 0.35 {
                theme.terrain_high_tint
            } else if slope > 0.25 || elev > 0.55 {
                theme.terrain_mid_tint
            } else {
                [
                    (theme.terrain_low_tint[0] + 0.10 * elev).clamp(0.0, 1.0),
                    (theme.terrain_low_tint[1] + 0.08 * elev).clamp(0.0, 1.0),
                    (theme.terrain_low_tint[2] + 0.06 * elev).clamp(0.0, 1.0),
                ]
            };
        }
    }

    let props_mesh = scenery::build_level_props(
        level,
        theme,
        &terrain_heights,
        (world_size_x, world_size_z),
        habit,
    );

    let surroundings = (!habit).then(|| landscape::surroundings(&terrain, theme));
    LevelMeshes {
        size: (world_size_x, world_size_z),
        terrain,
        terrain_heights,
        props: props_mesh,
        surroundings,
    }
}

fn build_level_scene(
    level: Option<&PlayableLevel>,
    theme: &BiomeTheme,
    habit: bool,
) -> (ClusterDag, VoxelGiGrid, Vec<f32>, f32, f32) {
    let LevelMeshes { size, terrain, terrain_heights, props, surroundings } =
        level_meshes(level, theme, habit);
    let mut meshes = vec![&terrain];
    meshes.extend(&surroundings);
    if !props.indices.is_empty() {
        meshes.push(&props);
    }
    let dag = if habit {
        ClusterDag::build_multi(&meshes)
    } else {
        ClusterDag::build_shared_grid(&meshes)
    };

    let mut gi_grid = VoxelGiGrid::new(26, 10, 26, [-52.0, -2.0, -52.0], 4.0);
    if let Some(level0) = dag.levels.first() {
        let leaf_bricks: Vec<VoxelBrickLod> = level0
            .cluster_ids
            .iter()
            .filter_map(|&cid| {
                dag.clusters[cid]
                    .voxel_brick_idx
                    .map(|bi| dag.voxels[bi].clone())
            })
            .collect();
        gi_grid.inject_bricks(&leaf_bricks);
        gi_grid.propagate_sun_sky_bounce(
            [0.45, 0.85, 0.30],
            [2.4, 2.25, 1.95],
            [0.45, 0.65, 0.95],
            2,
        );
    }
    (dag, gi_grid, terrain_heights, size.0, size.1)
}

fn apply_sculpt_stamps(
    terrain: &mut adaptive_geom::SourceMesh,
    stamps: &[live_link::level::SculptStamp],
    world_size_x: f32,
    world_size_z: f32,
) {
    if stamps.is_empty() || terrain.positions.is_empty() {
        return;
    }
    let vx = TERRAIN_GRID_N + 1;
    let vz = TERRAIN_GRID_N + 1;
    let cell_x = world_size_x / TERRAIN_GRID_N as f32;
    let cell_z = world_size_z / TERRAIN_GRID_N as f32;
    let half_x = world_size_x * 0.5;
    let half_z = world_size_z * 0.5;

    for st in stamps {
        let r2_max = st.radius * st.radius;
        if r2_max <= 1e-8 {
            continue;
        }
        let ix_min = (((st.center[0] - st.radius + half_x) / cell_x).floor() as isize)
            .clamp(0, TERRAIN_GRID_N as isize) as usize;
        let ix_max = (((st.center[0] + st.radius + half_x) / cell_x).ceil() as isize)
            .clamp(0, TERRAIN_GRID_N as isize) as usize;
        let iz_min = (((st.center[2] - st.radius + half_z) / cell_z).floor() as isize)
            .clamp(0, TERRAIN_GRID_N as isize) as usize;
        let iz_max = (((st.center[2] + st.radius + half_z) / cell_z).ceil() as isize)
            .clamp(0, TERRAIN_GRID_N as isize) as usize;

        for iz in iz_min..=iz_max {
            for ix in ix_min..=ix_max {
                let idx = iz * vx + ix;
                let p = terrain.positions[idx];
                let dx = p[0] - st.center[0];
                let dz = p[2] - st.center[2];
                let d2 = dx * dx + dz * dz;
                if d2 < r2_max {
                    let u = 1.0 - d2 / r2_max;
                    let w = u * u;
                    // BSLEVEL 1 stamps have no versioned elevation semantics.
                    // Preserve legacy replay even on high or low imported terrain.
                    // Studio rejects newly authored strokes that would snap it.
                    terrain.positions[idx][1] = (p[1] + st.delta_y * w).clamp(-8.0, 36.0);
                }
            }
        }
    }

    // Recompute central-difference normals over the deformed heightfield.
    for iz in 0..vz {
        let iz_d = iz.saturating_sub(1);
        let iz_u = (iz + 1).min(TERRAIN_GRID_N);
        let dz_span = ((iz_u - iz_d) as f32 * cell_z).max(1e-4);
        for ix in 0..vx {
            let ix_l = ix.saturating_sub(1);
            let ix_r = (ix + 1).min(TERRAIN_GRID_N);
            let dx_span = ((ix_r - ix_l) as f32 * cell_x).max(1e-4);
            let hl = terrain.positions[iz * vx + ix_l][1];
            let hr = terrain.positions[iz * vx + ix_r][1];
            let hd = terrain.positions[iz_d * vx + ix][1];
            let hu = terrain.positions[iz_u * vx + ix][1];
            let nx = (hl - hr) / dx_span;
            let nz = (hd - hu) / dz_span;
            let len = (nx * nx + 1.0 + nz * nz).sqrt().max(1e-6);
            terrain.normals[iz * vx + ix] = [nx / len, 1.0 / len, nz / len];
        }
    }
}

fn world_to_cell(x: f32, z: f32) -> (usize, usize) {
    let c = (((x + WORLD_HALF) / NAV_CELL_M as f32).floor() as isize).clamp(0, NAV_SIZE as isize - 1);
    let r = (((z + WORLD_HALF) / NAV_CELL_M as f32).floor() as isize).clamp(0, NAV_SIZE as isize - 1);
    (c as usize, r as usize)
}

fn cell_to_world(c: usize, r: usize) -> [f32; 2] {
    let x = -WORLD_HALF + (c as f32 + 0.5) * NAV_CELL_M as f32;
    let z = -WORLD_HALF + (r as f32 + 0.5) * NAV_CELL_M as f32;
    [x, z]
}

fn unblock_pad(nav: &mut NavGrid, center: (usize, usize)) {
    for dr in -1_isize..=1 {
        for dc in -1_isize..=1 {
            let nc = center.0 as isize + dc;
            let nr = center.1 as isize + dr;
            if nc >= 0 && nr >= 0 {
                nav.set_blocked(nc as usize, nr as usize, false);
            }
        }
    }
}

fn carve_corridor(nav: &mut NavGrid, mut a: (usize, usize), b: (usize, usize)) {
    nav.set_blocked(a.0, a.1, false);
    while a != b {
        if a.0 < b.0 {
            a.0 += 1;
        } else if a.0 > b.0 {
            a.0 -= 1;
        } else if a.1 < b.1 {
            a.1 += 1;
        } else if a.1 > b.1 {
            a.1 -= 1;
        }
        nav.set_blocked(a.0, a.1, false);
    }
}

#[inline]
fn dist_xz_sq(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dz = a[2] - b[2];
    dx * dx + dz * dz
}

#[inline]
fn dist3_sq(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    dx * dx + dy * dy + dz * dz
}

fn lerp_angle(from: f32, to: f32, t: f32) -> f32 {
    let mut diff = (to - from) % std::f32::consts::TAU;
    if diff > std::f32::consts::PI {
        diff -= std::f32::consts::TAU;
    } else if diff < -std::f32::consts::PI {
        diff += std::f32::consts::TAU;
    }
    from + diff * t
}

#[inline]
fn point_on_camera_boom(
    target: [f32; 3],
    desired_eye: [f32; 3],
    frac: f32,
    lift_y: f32,
) -> [f32; 3] {
    if frac >= 1.0 && lift_y <= 0.0 {
        return desired_eye;
    }
    [
        target[0] + (desired_eye[0] - target[0]) * frac,
        target[1] + (desired_eye[1] - target[1]) * frac + lift_y,
        target[2] + (desired_eye[2] - target[2]) * frac,
    ]
}

#[inline]
fn clamp_camera_lift(target: [f32; 3], eye_base: [f32; 3], lift_y: f32) -> f32 {
    let horiz = (eye_base[0] - target[0]).hypot(eye_base[2] - target[2]);
    let max_y = target[1] + (horiz * CAM_MAX_PITCH_RATIO).max(CAM_BASE_HEIGHT_OFFSET);
    let max_lift = (max_y - eye_base[1]).max(0.0);
    lift_y.clamp(0.0, max_lift)
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn norm3(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let l2 = dot3(v, v);
    if l2 > 1e-12 {
        let inv = 1.0 / l2.sqrt();
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        fallback
    }
}

struct CamBasis {
    eye: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
    forward: [f32; 3],
    cx: f32,
    cy: f32,
    proj_scale: f32,
}

impl CamBasis {
    fn from_camera(view: &CameraView, w: usize, h: usize) -> Self {
        let f = norm3(view.forward, [0.0, 0.0, -1.0]);
        let world_up = if f[1].abs() > 0.99 {
            [0.0, 0.0, 1.0]
        } else {
            [0.0, 1.0, 0.0]
        };
        let right = norm3(cross3(f, world_up), [1.0, 0.0, 0.0]);
        let up = cross3(right, f);
        let half_v = (view.fov_y_rad.clamp(0.05, 3.0) * 0.5).tan().max(1e-4);
        Self {
            eye: view.eye,
            right,
            up,
            forward: f,
            cx: w as f32 * 0.5,
            cy: h as f32 * 0.5,
            proj_scale: h as f32 / (2.0 * half_v),
        }
    }

    #[inline]
    fn to_cam(&self, p: [f32; 3]) -> [f32; 3] {
        let rel = [p[0] - self.eye[0], p[1] - self.eye[1], p[2] - self.eye[2]];
        [
            dot3(rel, self.right),
            dot3(rel, self.up),
            dot3(rel, self.forward),
        ]
    }

    #[inline]
    fn project_cam(&self, c: [f32; 3]) -> (f32, f32, f32) {
        let inv_z = 1.0 / c[2];
        (
            self.cx + c[0] * inv_z * self.proj_scale,
            self.cy - c[1] * inv_z * self.proj_scale,
            inv_z,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn shade_world_vertex(
    pos: [f32; 3],
    norm: [f32; 3],
    albedo: [f32; 3],
    is_foliage: bool,
    gi_grid: &VoxelGiGrid,
    sun_dir: [f32; 3],
    cam_eye: [f32; 3],
    sun_rad: [f32; 3],
    sky: &sky::Sky,
) -> [f32; 3] {
    let raw_ndotl = dot3(norm, sun_dir);
    let ndotl = if is_foliage {
        raw_ndotl.abs().max(0.28)
    } else {
        raw_ndotl.max(0.0)
    };
    let irr = gi_grid.sample_irradiance(pos, norm);
    let ambient = sky.ambient(norm[1]);
    let out = std::array::from_fn(|k| {
        let light = sun_rad[k] * ndotl + irr[k] * 0.40 + ambient[k] + 0.16 * (1. - norm[1].max(0.));
        let lit = albedo[k] * light;
        (lit / (1.0 + 0.32 * lit)).clamp(0.0, 1.0)
    });
    sky.apply_haze(out, pos, cam_eye)
}

fn draw_world_triangle(
    buf: &mut [u8],
    depth: &mut [f32],
    (w, h): (usize, usize),
    cam: &CamBasis,
    verts: [[f32; 3]; 3],
    cols: [[f32; 3]; 3],
    texture: Option<&RunnerMaterial>,
) {
    project_triangle(cam, verts, cols, |tri| {
        let [a,b,c] = tri.points;
        let [ca,cb,cc] = tri.colors;
        raster_tri_z(buf,depth,w,h,a,b,c,ca,cb,cc,texture);
    });
}

#[derive(Clone,Copy)]
struct Projected {
    points: [(f32,f32,f32);3],
    colors: [[f32;3];3],
}

const Z_NEAR: f32 = 0.25;

fn project_triangle(cam: &CamBasis, verts: [[f32;3];3], cols: [[f32;3];3], mut emit: impl FnMut(Projected)) {
    let cv = [
        cam.to_cam(verts[0]),
        cam.to_cam(verts[1]),
        cam.to_cam(verts[2]),
    ];

    let mut inside_idx = [0usize; 3];
    let mut outside_idx = [0usize; 3];
    let mut in_n = 0usize;
    let mut out_n = 0usize;
    for (i, c) in cv.iter().enumerate() {
        if c[2] >= Z_NEAR {
            inside_idx[in_n] = i;
            in_n += 1;
        } else {
            outside_idx[out_n] = i;
            out_n += 1;
        }
    }

    match in_n {
        0 => {}
        3 => {
            let p0 = cam.project_cam(cv[0]);
            let p1 = cam.project_cam(cv[1]);
            let p2 = cam.project_cam(cv[2]);
            emit(Projected { points: [p0, p1, p2], colors: [cols[0], cols[1], cols[2]] });
        }
        1 => {
            let i0 = inside_idx[0];
            let o1 = (i0 + 1) % 3;
            let o2 = (i0 + 2) % 3;
            let (p1, c1) = clip_edge_near(cv[i0], cols[i0], cv[o1], cols[o1], Z_NEAR);
            let (p2, c2) = clip_edge_near(cv[i0], cols[i0], cv[o2], cols[o2], Z_NEAR);
            emit(Projected { points: [cam.project_cam(cv[i0]), cam.project_cam(p1), cam.project_cam(p2)], colors: [cols[i0], c1, c2] });
        }
        2 => {
            let o = outside_idx[0];
            let i0 = (o + 1) % 3;
            let i1 = (o + 2) % 3;
            let (a, ca) = clip_edge_near(cv[i0], cols[i0], cv[o], cols[o], Z_NEAR);
            let (b, cb) = clip_edge_near(cv[i1], cols[i1], cv[o], cols[o], Z_NEAR);
            let pi0 = cam.project_cam(cv[i0]);
            let pi1 = cam.project_cam(cv[i1]);
            let pa = cam.project_cam(a);
            let pb = cam.project_cam(b);
            // Pick the clipped-quad diagonal deterministically from the two
            // inside vertices so both windings split the quad identically.
            let split_i1_a = cv[i0][0]
                .total_cmp(&cv[i1][0])
                .then_with(|| cv[i0][1].total_cmp(&cv[i1][1]))
                .then_with(|| cv[i0][2].total_cmp(&cv[i1][2]))
                .is_le();
            if split_i1_a {
                emit(Projected { points: [pi0, pi1, pa], colors: [cols[i0], cols[i1], ca] });
                emit(Projected { points: [pi1, pb, pa], colors: [cols[i1], cb, ca] });
            } else {
                emit(Projected { points: [pi0, pi1, pb], colors: [cols[i0], cols[i1], cb] });
                emit(Projected { points: [pi0, pb, pa], colors: [cols[i0], cb, ca] });
            }
        }
        _ => {}
    }
}

#[inline]
fn clip_edge_near(
    a: [f32; 3],
    ca: [f32; 3],
    b: [f32; 3],
    cb: [f32; 3],
    z_near: f32,
) -> ([f32; 3], [f32; 3]) {
    let dz = f64::from(a[2]) - f64::from(b[2]);
    let t = if dz > 0.0 {
        ((f64::from(a[2]) - f64::from(z_near)) / dz).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (
        [
            (f64::from(a[0]) + (f64::from(b[0]) - f64::from(a[0])) * t) as f32,
            (f64::from(a[1]) + (f64::from(b[1]) - f64::from(a[1])) * t) as f32,
            z_near,
        ],
        [
            (f64::from(ca[0]) + (f64::from(cb[0]) - f64::from(ca[0])) * t) as f32,
            (f64::from(ca[1]) + (f64::from(cb[1]) - f64::from(ca[1])) * t) as f32,
            (f64::from(ca[2]) + (f64::from(cb[2]) - f64::from(ca[2])) * t) as f32,
        ],
    )
}

mod raster;
use raster::raster_tri_z;

#[allow(clippy::too_many_arguments)]
fn draw_box(
    buf: &mut [u8],
    depth: &mut [f32],
    w: usize,
    h: usize,
    cam: &CamBasis,
    center: [f32; 3],
    half: [f32; 3],
    yaw: f32,
    base_col: [f32; 3],
    sun_dir: [f32; 3],
) {
    let (sy, cy) = yaw.sin_cos();
    let local = [
        [-half[0], -half[1], -half[2]],
        [half[0], -half[1], -half[2]],
        [half[0], half[1], -half[2]],
        [-half[0], half[1], -half[2]],
        [-half[0], -half[1], half[2]],
        [half[0], -half[1], half[2]],
        [half[0], half[1], half[2]],
        [-half[0], half[1], half[2]],
    ];
    let mut corners = [[0.0_f32; 3]; 8];
    for (i, lp) in local.iter().enumerate() {
        corners[i] = [
            center[0] + lp[0] * cy - lp[2] * sy,
            center[1] + lp[1],
            center[2] + lp[0] * sy + lp[2] * cy,
        ];
    }
    draw_box_faces(buf, depth, w, h, cam, corners,
        [[cy, 0., -sy], [0., 1., 0.], [sy, 0., cy]], base_col, sun_dir);
}

#[allow(clippy::too_many_arguments)]
fn draw_box_faces(
    buf: &mut [u8], depth: &mut [f32], w: usize, h: usize, cam: &CamBasis,
    corners: [[f32; 3]; 8], [x, y, z]: [[f32; 3]; 3],
    base_col: [f32; 3], sun_dir: [f32; 3],
) {
    let faces = [
        ([4, 5, 6, 7], z),
        ([1, 0, 3, 2], z.map(|n| -n)),
        ([5, 1, 2, 6], x),
        ([0, 4, 7, 3], x.map(|n| -n)),
        ([3, 7, 6, 2], y),
        ([0, 1, 5, 4], y.map(|n| -n)),
    ];
    for (f, n) in faces {
        let quad = f.map(|i| corners[i]);
        draw_quad(buf, depth, (w, h), cam, quad, n, base_col, sun_dir, None);
    }
}

/// One sun-lit face, wound bottom left, bottom right, top right, top left as
/// seen from outside. A texture covers it once.
#[allow(clippy::too_many_arguments)]
fn draw_quad(
    buf: &mut [u8],
    depth: &mut [f32],
    size: (usize, usize),
    cam: &CamBasis,
    quad: [[f32; 3]; 4],
    normal: [f32; 3],
    base_col: [f32; 3],
    sun_dir: [f32; 3],
    texture: Option<&RunnerMaterial>,
) {
    let shade = 0.34 + 0.66 * dot3(normal, sun_dir).max(0.0);
    let c = base_col.map(|v| (v * shade).clamp(0.0, 1.0));
    // Textured faces carry [u, v, light] in place of vertex colors.
    let attrs = if texture.is_some() {
        [[0., 1., shade], [1., 1., shade], [1., 0., shade], [0., 0., shade]]
    } else {
        [c; 4]
    };
    for tri in [[0, 1, 2], [0, 2, 3]] {
        draw_world_triangle(
            buf,
            depth,
            size,
            cam,
            tri.map(|i| quad[i]),
            tri.map(|i| attrs[i]),
            texture,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_octahedron(
    buf: &mut [u8],
    depth: &mut [f32],
    w: usize,
    h: usize,
    cam: &CamBasis,
    center: [f32; 3],
    radius: f32,
    height: f32,
    yaw: f32,
    col_outer: [f32; 3],
    col_tip: [f32; 3],
    sun_dir: [f32; 3],
) {
    let (sy, cy) = yaw.sin_cos();
    let top = [center[0], center[1] + height, center[2]];
    let bot = [center[0], center[1] - height, center[2]];
    let ring_local = [
        [radius, 0.0, 0.0],
        [0.0, 0.0, radius],
        [-radius, 0.0, 0.0],
        [0.0, 0.0, -radius],
    ];
    let mut ring = [[0.0_f32; 3]; 4];
    for (i, lp) in ring_local.iter().enumerate() {
        ring[i] = [
            center[0] + lp[0] * cy - lp[2] * sy,
            center[1],
            center[2] + lp[0] * sy + lp[2] * cy,
        ];
    }
    for i in 0..4 {
        let j = (i + 1) % 4;
        let n_top = norm3(
            cross3(
                [ring[i][0] - top[0], ring[i][1] - top[1], ring[i][2] - top[2]],
                [ring[j][0] - top[0], ring[j][1] - top[1], ring[j][2] - top[2]],
            ),
            [0.0, 1.0, 0.0],
        );
        let shade_t = 0.58 + 0.42 * dot3(n_top, sun_dir).abs();
        let co_t = [
            (col_outer[0] * shade_t).clamp(0.0, 1.0),
            (col_outer[1] * shade_t).clamp(0.0, 1.0),
            (col_outer[2] * shade_t).clamp(0.0, 1.0),
        ];
        draw_world_triangle(
            buf,
            depth,
            (w, h),
            cam,
            [top, ring[i], ring[j]],
            [col_tip, co_t, co_t],
            None,
        );
        draw_world_triangle(
            buf,
            depth,
            (w, h),
            cam,
            [bot, ring[j], ring[i]],
            [col_tip, co_t, co_t],
            None,
        );
    }
}

fn draw_shadow_disc(
    buf: &mut [u8],
    depth: &mut [f32],
    w: usize,
    h: usize,
    cam: &CamBasis,
    center: [f32; 3],
    radius: f32,
) {
    const SEGS: usize = 10;
    let dark = [0.05, 0.07, 0.10];
    let mut prev = [center[0] + radius, center[1], center[2]];
    for s in 1..=SEGS {
        let ang = (s as f32 / SEGS as f32) * std::f32::consts::TAU;
        let next = [
            center[0] + ang.cos() * radius,
            center[1],
            center[2] + ang.sin() * radius,
        ];
        draw_world_triangle(
            buf,
            depth,
            (w, h),
            cam,
            [center, prev, next],
            [dark, dark, dark],
            None,
        );
        prev = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_camera(w: usize, h: usize) -> CamBasis {
        CamBasis::from_camera(
            &CameraView {
                eye: [0.0, 0.0, 0.0],
                forward: [0.0, 0.0, -1.0],
                fov_y_rad: std::f32::consts::FRAC_PI_2,
                viewport_w: w as u32,
                viewport_h: h as u32,
                enable_frustum: false,
                enable_backface: false,
            },
            w,
            h,
        )
    }

    fn sub3_f64(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
        [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
    }

    fn dot3_f64(a: [f64; 3], b: [f64; 3]) -> f64 {
        a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
    }

    fn cross3_f64(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    }

    /// Exact camera-ray intersection returning `(z_cam, barycentric)` for a pixel center.
    fn intersect_pixel_ray(
        cam: &CamBasis,
        px: usize,
        py: usize,
        verts: [[f32; 3]; 3],
    ) -> Option<(f64, [f64; 3])> {
        let dir = [
            f64::from((px as f32 + 0.5 - cam.cx) / cam.proj_scale),
            f64::from((cam.cy - (py as f32 + 0.5)) / cam.proj_scale),
            1.0_f64,
        ];
        let [v0, v1, v2] = verts.map(|v| {
            let c = cam.to_cam(v);
            [f64::from(c[0]), f64::from(c[1]), f64::from(c[2])]
        });
        let e1 = sub3_f64(v1, v0);
        let e2 = sub3_f64(v2, v0);
        let pvec = cross3_f64(dir, e2);
        let det = dot3_f64(e1, pvec);
        if det.abs() < 1e-12 {
            return None;
        }
        let inv_det = 1.0 / det;
        let tvec = [-v0[0], -v0[1], -v0[2]];
        let u = dot3_f64(tvec, pvec) * inv_det;
        let qvec = cross3_f64(tvec, e1);
        let v = dot3_f64(dir, qvec) * inv_det;
        let w = 1.0 - u - v;
        let t = dot3_f64(e2, qvec) * inv_det;
        if t > 0.0 && u >= -1e-9 && v >= -1e-9 && w >= -1e-9 {
            Some((t, [w, u, v]))
        } else {
            None
        }
    }

    fn assert_matches_analytical(
        buf: &[u8],
        depth: &[f32],
        (w, h): (usize, usize),
        cam: &CamBasis,
        verts: [[f32; 3]; 3],
        cols: [[f32; 3]; 3],
        z_near: f64,
    ) -> usize {
        let mut checked = 0usize;
        for py in 0..h {
            for px in 0..w {
                let idx = py * w + px;
                let inv_z = depth[idx];
                let hit = intersect_pixel_ray(cam, px, py, verts)
                    .filter(|(z, _)| *z >= z_near - 1e-5);
                if inv_z > 0.0 {
                    let (z_hit, bary) = hit.unwrap_or_else(|| {
                        panic!("pixel ({px}, {py}) rasterized outside triangle")
                    });
                    assert!(
                        inv_z <= (1.0 / z_near) as f32 + 1e-4,
                        "pixel ({px}, {py}) bypassed near plane: inv_z={inv_z}"
                    );
                    assert!(
                        (inv_z - (1.0 / z_hit) as f32).abs() < 2e-3,
                        "pixel ({px}, {py}) depth mismatch: got {inv_z}, expected {}",
                        1.0 / z_hit
                    );
                    let off = idx * 4;
                    let got = [buf[off + 2], buf[off + 1], buf[off]];
                    for k in 0..3 {
                        let exp = (bary[0] * f64::from(cols[0][k])
                            + bary[1] * f64::from(cols[1][k])
                            + bary[2] * f64::from(cols[2][k]))
                        .clamp(0.0, 1.0);
                        let exp_u8 = (exp * 255.0 + 0.5) as u8;
                        assert!(
                            got[k].abs_diff(exp_u8) <= 1,
                            "pixel ({px}, {py}) ch {k}: got {}, expected {} (z={z_hit:.3})",
                            got[k],
                            exp_u8
                        );
                    }
                    assert_eq!(buf[off + 3], 255);
                    checked += 1;
                } else if let Some((z_hit, bary)) = hit {
                    // Only allow unrasterized pixels right on the triangle boundary.
                    let min_b = bary[0].min(bary[1]).min(bary[2]);
                    assert!(
                        min_b < 0.015 || (z_hit - z_near).abs() < 1e-3,
                        "interior pixel ({px}, {py}) missing: min_b={min_b}, z={z_hit}"
                    );
                }
            }
        }
        checked
    }

    #[test]
    fn perspective_correct_oblique_color_matches_ray_intersection() {
        let (w, h) = (64usize, 64usize);
        let cam = test_camera(w, h);
        // 9:1 depth ratio makes affine interpolation diverge sharply from exact perspective.
        let verts = [
            [-0.8, -0.6, -1.0],
            [7.2, -5.4, -9.0],
            [0.0, 5.4, -9.0],
        ];
        let cols = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

        let mut buf_a = vec![0u8; w * h * 4];
        let mut depth_a = vec![0.0f32; w * h];
        draw_world_triangle(&mut buf_a, &mut depth_a, (w, h), &cam, verts, cols, None);
        let checked = assert_matches_analytical(&buf_a, &depth_a, (w, h), &cam, verts, cols, 0.25);
        assert!(checked > 500, "expected large triangle coverage, got {checked}");

        // Sample a pixel midway between near red vertex and far green/blue vertices.
        let (px, py) = (32usize, 42usize);
        let (z_hit, bary) = intersect_pixel_ray(&cam, px, py, verts).unwrap();
        assert!(z_hit < 3.0 && bary[0] > 0.65);
        let got_r = buf_a[(py * w + px) * 4 + 2];
        let exp_r = (bary[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        assert!(got_r.abs_diff(exp_r) <= 1, "got R={got_r}, expected {exp_r}");

        // Reversed winding must produce identical pixels and depth.
        let mut buf_b = vec![0u8; w * h * 4];
        let mut depth_b = vec![0.0f32; w * h];
        draw_world_triangle(
            &mut buf_b,
            &mut depth_b,
            (w, h),
            &cam,
            [verts[0], verts[2], verts[1]],
            [cols[0], cols[2], cols[1]],
            None,
        );
        assert_eq!(buf_a, buf_b);
        assert_eq!(depth_a, depth_b);
    }

    #[test]
    fn near_clipped_oblique_color_matches_unclipped_ray_intersection() {
        let (w, h) = (64usize, 64usize);
        let cam = test_camera(w, h);
        let cases = [
            // in_n == 1: single vertex in front of Z_NEAR = 0.25, two behind.
            (
                [[-0.3, -0.25, -1.2], [0.4, -0.2, 0.5], [0.0, 0.35, 0.4]],
                [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            ),
            // in_n == 2: two vertices in front of Z_NEAR = 0.25, one behind.
            (
                [[-0.7, -0.6, -1.6], [0.9, -0.5, -1.2], [0.0, 0.25, 0.35]],
                [[1.0, 0.1, 0.0], [0.0, 0.9, 0.2], [0.1, 0.0, 1.0]],
            ),
        ];

        for (verts, cols) in cases {
            let mut ref_buf = vec![0u8; w * h * 4];
            let mut ref_depth = vec![0.0f32; w * h];
            draw_world_triangle(
                &mut ref_buf,
                &mut ref_depth,
                (w, h),
                &cam,
                verts,
                cols,
                None,
            );
            let checked =
                assert_matches_analytical(&ref_buf, &ref_depth, (w, h), &cam, verts, cols, 0.25);
            assert!(checked > 100, "expected clipped coverage, got {checked}");

            // All cyclic rotations and reversed winding must produce identical
            // coverage and match depth/color within f32 permutation rounding.
            for rot in 0..3 {
                let rv = [verts[rot], verts[(rot + 1) % 3], verts[(rot + 2) % 3]];
                let rc = [cols[rot], cols[(rot + 1) % 3], cols[(rot + 2) % 3]];
                for (fv, fc) in [
                    (rv, rc),
                    ([rv[0], rv[2], rv[1]], [rc[0], rc[2], rc[1]]),
                ] {
                    let mut buf = vec![0u8; w * h * 4];
                    let mut depth = vec![0.0f32; w * h];
                    draw_world_triangle(&mut buf, &mut depth, (w, h), &cam, fv, fc, None);
                    for (idx, (&d, &rd)) in depth.iter().zip(ref_depth.iter()).enumerate() {
                        assert_eq!(
                            d > 0.0,
                            rd > 0.0,
                            "rotation {rot} coverage diverged at pixel {idx}"
                        );
                        assert!(
                            (d - rd).abs() <= 1e-5,
                            "rotation {rot} depth diverged at pixel {idx}: {d} vs {rd}"
                        );
                        let off = idx * 4;
                        for ch in 0..4 {
                            assert!(
                                buf[off + ch].abs_diff(ref_buf[off + ch]) <= 1,
                                "rotation {rot} pixel {idx} ch {ch}: {} vs {}",
                                buf[off + ch],
                                ref_buf[off + ch]
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn shared_edges_have_no_gaps_or_overdraw_across_windings() {
        let (w, h) = (32usize, 32usize);
        let p_a = (8.5f32, 8.5f32, 1.0f32);
        let p_b = (24.5f32, 8.5f32, 1.0f32);
        let p_c = (24.5f32, 24.5f32, 1.0f32);
        let p_d = (8.5f32, 24.5f32, 1.0f32);
        let center = (16.5f32, 16.5f32, 1.0f32);

        // Two triangles sharing a diagonal directly through pixel centers.
        let tri_pairs = [
            ([p_a, p_b, p_c], [p_a, p_c, p_d]),
            ([p_a, p_b, p_d], [p_b, p_c, p_d]),
        ];
        for (t0, t1) in tri_pairs {
            for rev0 in [false, true] {
                for rev1 in [false, true] {
                    let a = if rev0 { [t0[0], t0[2], t0[1]] } else { t0 };
                    let b = if rev1 { [t1[0], t1[2], t1[1]] } else { t1 };
                    let mut ba = vec![0u8; w * h * 4];
                    let mut da = vec![0.0f32; w * h];
                    let mut bb = vec![0u8; w * h * 4];
                    let mut db = vec![0.0f32; w * h];
                    raster_tri_z(
                        &mut ba,
                        &mut da,
                        w,
                        h,
                        a[0],
                        a[1],
                        a[2],
                        [1.0, 0.0, 0.0],
                        [1.0, 0.0, 0.0],
                        [1.0, 0.0, 0.0],
                        None,
                    );
                    raster_tri_z(
                        &mut bb,
                        &mut db,
                        w,
                        h,
                        b[0],
                        b[1],
                        b[2],
                        [0.0, 1.0, 0.0],
                        [0.0, 1.0, 0.0],
                        [0.0, 1.0, 0.0],
                        None,
                    );
                    for py in 0..h {
                        for px in 0..w {
                            let idx = py * w + px;
                            let inside_sq = (8..24).contains(&px) && (8..24).contains(&py);
                            let count = usize::from(da[idx] > 0.0) + usize::from(db[idx] > 0.0);
                            assert_eq!(
                                count,
                                usize::from(inside_sq),
                                "pixel ({px}, {py}) rev=({rev0},{rev1}) count={count}"
                            );
                        }
                    }
                }
            }
        }

        // Four-triangle fan sharing horizontal, vertical and diagonal edges plus center vertex.
        let fan = [
            [center, p_a, p_b],
            [center, p_b, p_c],
            [center, p_c, p_d],
            [center, p_d, p_a],
        ];
        let mut counts = vec![0usize; w * h];
        for (i, tri) in fan.iter().enumerate() {
            let mut b = vec![0u8; w * h * 4];
            let mut d = vec![0.0f32; w * h];
            let t = if i % 2 == 1 {
                [tri[0], tri[2], tri[1]]
            } else {
                *tri
            };
            raster_tri_z(
                &mut b,
                &mut d,
                w,
                h,
                t[0],
                t[1],
                t[2],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                None,
            );
            for (c, &dv) in counts.iter_mut().zip(d.iter()) {
                if dv > 0.0 {
                    *c += 1;
                }
            }
        }
        for py in 0..h {
            for px in 0..w {
                let inside_sq = (8..24).contains(&px) && (8..24).contains(&py);
                assert_eq!(
                    counts[py * w + px],
                    usize::from(inside_sq),
                    "fan pixel ({px}, {py}) coverage mismatch"
                );
            }
        }
    }

    #[test]
    fn near_clipped_shared_edge_is_watertight() {
        let (w, h) = (64usize, 64usize);
        let cam = test_camera(w, h);
        // Quad crossing Z_NEAR = 0.25: triangle A has in_n == 2, triangle B has in_n == 1.
        let v0 = [-0.6, -0.5, -1.5];
        let v1 = [0.7, -0.5, -1.5];
        let v2 = [0.7, 0.35, 0.4];
        let v3 = [-0.6, 0.35, 0.4];
        let c = [1.0, 0.8, 0.2];

        for rev in [false, true] {
            let ta = if rev { [v0, v2, v1] } else { [v0, v1, v2] };
            let tb = if rev { [v0, v3, v2] } else { [v0, v2, v3] };
            let mut ba = vec![0u8; w * h * 4];
            let mut da = vec![0.0f32; w * h];
            let mut bb = vec![0u8; w * h * 4];
            let mut db = vec![0.0f32; w * h];
            draw_world_triangle(&mut ba, &mut da, (w, h), &cam, ta, [c; 3], None);
            draw_world_triangle(&mut bb, &mut db, (w, h), &cam, tb, [c; 3], None);

            let mut covered = 0usize;
            for py in 0..h {
                for px in 0..w {
                    let idx = py * w + px;
                    let ca = da[idx] > 0.0;
                    let cb = db[idx] > 0.0;
                    assert!(
                        !(ca && cb),
                        "double-draw at ({px}, {py}) rev={rev}"
                    );
                    if ca || cb {
                        covered += 1;
                    } else if let Some((z, _)) = intersect_pixel_ray(&cam, px, py, ta)
                        .or_else(|| intersect_pixel_ray(&cam, px, py, tb))
                        && z > 0.251
                    {
                        let ha = intersect_pixel_ray(&cam, px, py, ta);
                        let hb = intersect_pixel_ray(&cam, px, py, tb);
                        let on_outer = match (ha, hb) {
                            (Some((_, ba)), None) => ba[0].min(ba[1]).min(ba[2]) < 0.015,
                            (None, Some((_, bb))) => bb[0].min(bb[1]).min(bb[2]) < 0.015,
                            _ => false,
                        };
                        assert!(on_outer, "gap at interior clipped pixel ({px}, {py}) z={z}");
                    }
                }
            }
            assert!(covered > 200, "expected substantial clipped quad coverage, got {covered}");
        }
    }

    #[test]
    fn texture_perspective_wide_coords_and_nan_safety() {
        let (w, h) = (64usize, 64usize);
        let cam = test_camera(w, h);
        let mut game = PlayableGame::new();
        let mut doc = LiveDocument::new();
        // 2x2 RGBA8 checkerboard: top-left red, top-right green, bottom-left blue, bottom-right white.
        let tex_px: [u8; 16] = [
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
        ];
        doc.db.upsert(
            "textures://hero/painted_albedo.png",
            AssetKind::Texture,
            tex_px.to_vec(),
            BTreeMap::from([
                ("width".into(), "2".into()),
                ("height".into(), "2".into()),
                ("format".into(), "rgba8".into()),
            ]),
        );
        let mat = game.prepare_runner_material(&mut doc, 0).unwrap();

        let verts = [
            [-0.8, -0.6, -1.0],
            [7.2, -5.4, -9.0],
            [0.0, 5.4, -9.0],
        ];
        let uvs = [[0.0, 1.0, 1.0], [1.0, 1.0, 1.0], [0.5, 0.0, 1.0]];
        let mut buf = vec![0u8; w * h * 4];
        let mut depth = vec![0.0f32; w * h];
        draw_world_triangle(&mut buf, &mut depth, (w, h), &cam, verts, uvs, Some(&mat));

        let mut tex_checked = 0usize;
        for py in 0..h {
            for px in 0..w {
                let idx = py * w + px;
                if depth[idx] > 0.0 {
                    let (_, bary) = intersect_pixel_ray(&cam, px, py, verts).unwrap();
                    let u = (bary[0] * f64::from(uvs[0][0])
                        + bary[1] * f64::from(uvs[1][0])
                        + bary[2] * f64::from(uvs[2][0])) as f32;
                    let v = (bary[0] * f64::from(uvs[0][1])
                        + bary[1] * f64::from(uvs[1][1])
                        + bary[2] * f64::from(uvs[2][1])) as f32;
                    let exp = mat.shade(u, v, 1.0).map(|c| (c.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
                    let off = idx * 4;
                    let got = [buf[off + 2], buf[off + 1], buf[off]];
                    // Avoid false positives right on a 0.5 texel seam from f32 rounding.
                    if (u - 0.5).abs() > 0.02 && (v - 0.5).abs() > 0.02 {
                        assert_eq!(got, exp, "texel mismatch at ({px}, {py}) uv=({u:.3},{v:.3})");
                        tex_checked += 1;
                    }
                }
            }
        }
        assert!(tex_checked > 300);

        // Wide-coordinate path (i128) shares an edge cleanly with fast path (i64).
        let mut wide_a = vec![0u8; 32 * 32 * 4];
        let mut wide_da = vec![0.0f32; 32 * 32];
        let mut wide_b = vec![0u8; 32 * 32 * 4];
        let mut wide_db = vec![0.0f32; 32 * 32];
        raster_tri_z(
            &mut wide_a,
            &mut wide_da,
            32,
            32,
            (0.0, 16.5, 1.0),
            (32.0, 16.5, 1.0),
            (16.0, 2_000_001.0, 1.0),
            [1.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            None,
        );
        raster_tri_z(
            &mut wide_b,
            &mut wide_db,
            32,
            32,
            (0.0, 16.5, 1.0),
            (16.0, -1_999_999.0, 1.0),
            (32.0, 16.5, 1.0),
            [0.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
            None,
        );
        for px in 1..31 {
            let idx = 16 * 32 + px;
            assert_eq!(
                usize::from(wide_da[idx] > 0.0) + usize::from(wide_db[idx] > 0.0),
                1,
                "wide/fast seam mismatch at x={px}"
            );
        }

        // Non-finite inputs must be ignored without panicking or writing pixels.
        let mut nan_buf = vec![0u8; 16 * 16 * 4];
        let mut nan_depth = vec![0.0f32; 16 * 16];
        raster_tri_z(
            &mut nan_buf,
            &mut nan_depth,
            16,
            16,
            (f32::NAN, 0.0, 1.0),
            (10.0, 0.0, 1.0),
            (0.0, 10.0, 1.0),
            [1.0; 3],
            [1.0; 3],
            [1.0; 3],
            None,
        );
        assert!(nan_depth.iter().all(|&d| d == 0.0));
    }
}
