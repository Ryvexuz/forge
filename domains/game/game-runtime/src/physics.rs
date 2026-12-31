//! Replaceable physics facade for the playable runtime (Node 4.1, GAP2-11).
//!
//! [`PhysicsWorld`] is the seam between gameplay code and a physics engine. Two backends
//! implement it:
//!
//! * [`KinematicFallback`] is the default. It is the runner's original column integrator
//!   (gravity, world-edge clamp, barycentric heightfield grounding with step-down snapping),
//!   moved here operation for operation so the default `PlayableGame` stays bit-for-bit
//!   identical to the pre-facade build. Bodies do not collide with each other.
//! * [`EnginePhysicsWorld`] wraps our own engine (`platform/bodies`): solid ground, boxes and capsules
//!   that push each other, and nothing fast goes through anything. It is opt-in through
//!   [`crate::play::PlayConfig::use_engine_physics`].
//!
//! Both backends share these conventions:
//!
//! * Bodies are placed and reported by their **base**: the bottom-centre point of the shape
//!   in its upright pose (a box's bottom face centre, a capsule's lowest point). That is the
//!   runner's "feet" convention, so the fallback never converts coordinates and stays exact.
//!   `center = base + [0, base_offset, 0]` for upright shapes.
//! * Capsules are character bodies. They never rotate, are clamped to the terrain's world
//!   edge, and snap down onto the ground when they were grounded and the ground is at most
//!   [`PhysicsSettings::snap_down_m`] below (stairs and downhill running). Boxes are free props.
//! * Heights use the [`TerrainField`] layout: `(grid_n + 1)^2` row-major heights where the
//!   row index advances along +z, centred on the origin, triangulated as
//!   `[i00, i01, i10]` / `[i10, i01, i11]`. That is both `SourceMesh::terrain_grid` and the
//!   split of the engine's ground, so both agree.

use bodies::body::{BodyId as EngineId, Kind};
use bodies::collider::Material;
use bodies::hull::Hull;
use bodies::math::{Pose, Quat, Vec3 as Point};
use bodies::shape::{Capsule, Shape, ShapeError};
use bodies::surface::Height;
use bodies::world::{Config, Error, NewBody, NewCollider, Weight, World};

/// A world-space vector or point in metres.
pub type Vec3 = [f32; 3];

/// Exact barycentric lookup into a `(grid_n + 1)^2` row-major height grid that spans
/// `world_size` metres centred on the origin.
///
/// This is the single implementation behind `PlayableGame::terrain_height_at` and
/// [`TerrainField::height_at`]. Keep the operation order unchanged: the kinematic runner's
/// bit-for-bit replay depends on it.
pub fn sample_terrain_height(
    heights: &[f32],
    grid_n: usize,
    world_size: f32,
    x: f32,
    z: f32,
) -> f32 {
    let vx = grid_n + 1;
    let cell = world_size / grid_n as f32;
    let half = world_size * 0.5;
    let fx = ((x + half) / cell).clamp(0.0, (grid_n as f32) - 1e-4);
    let fz = ((z + half) / cell).clamp(0.0, (grid_n as f32) - 1e-4);
    let ix = (fx.floor() as usize).min(grid_n - 1);
    let iz = (fz.floor() as usize).min(grid_n - 1);
    let tx = fx - ix as f32;
    let tz = fz - iz as f32;

    let i00 = iz * vx + ix;
    let i10 = i00 + 1;
    let i01 = (iz + 1) * vx + ix;
    let i11 = i01 + 1;

    let h00 = heights[i00];
    let h10 = heights[i10];
    let h01 = heights[i01];
    let h11 = heights[i11];

    // `terrain_grid` splits quad into [i00, i01, i10] (tx + tz <= 1) and [i10, i01, i11].
    if tx + tz <= 1.0 {
        h00 + tx * (h10 - h00) + tz * (h01 - h00)
    } else {
        h11 + (1.0 - tx) * (h01 - h11) + (1.0 - tz) * (h10 - h11)
    }
}

/// Exact barycentric lookup into a `(grid_n + 1)^2` row-major height grid that spans
/// `world_size_x` metres along X and `world_size_z` metres along Z, centred on the origin.
pub fn sample_terrain_height_rect(
    heights: &[f32],
    grid_n: usize,
    world_size_x: f32,
    world_size_z: f32,
    x: f32,
    z: f32,
) -> f32 {
    let vx = grid_n + 1;
    let cell_x = world_size_x / grid_n as f32;
    let cell_z = world_size_z / grid_n as f32;
    let half_x = world_size_x * 0.5;
    let half_z = world_size_z * 0.5;
    let fx = ((x + half_x) / cell_x).clamp(0.0, (grid_n as f32) - 1e-4);
    let fz = ((z + half_z) / cell_z).clamp(0.0, (grid_n as f32) - 1e-4);
    let ix = (fx.floor() as usize).min(grid_n - 1);
    let iz = (fz.floor() as usize).min(grid_n - 1);
    let tx = fx - ix as f32;
    let tz = fz - iz as f32;

    let i00 = iz * vx + ix;
    let i10 = i00 + 1;
    let i01 = (iz + 1) * vx + ix;
    let i11 = i01 + 1;

    let h00 = heights[i00];
    let h10 = heights[i10];
    let h01 = heights[i01];
    let h11 = heights[i11];

    if tx + tz <= 1.0 {
        h00 + tx * (h10 - h00) + tz * (h01 - h00)
    } else {
        h11 + (1.0 - tx) * (h01 - h11) + (1.0 - tz) * (h10 - h11)
    }
}

/// A square or rectangular heightfield centred on the origin.
#[derive(Clone, Debug, PartialEq)]
pub struct TerrainField {
    grid_n: usize,
    world_size: f32,
    world_size_z: f32,
    heights: Vec<f32>,
}

impl TerrainField {
    /// `heights` holds `(grid_n + 1)^2` world-space heights, row-major with rows along +z.
    pub fn new(grid_n: usize, world_size: f32, heights: Vec<f32>) -> Result<Self, String> {
        Self::new_rect(grid_n, world_size, world_size, heights)
    }

    /// Creates a rectangular heightfield spanning `world_size_x` along X and `world_size_z`
    /// along Z, centred on the origin.
    pub fn new_rect(
        grid_n: usize,
        world_size_x: f32,
        world_size_z: f32,
        heights: Vec<f32>,
    ) -> Result<Self, String> {
        if grid_n == 0 {
            return Err("terrain grid needs at least one cell".into());
        }
        if !world_size_x.is_finite() || world_size_x <= 0.0 {
            return Err(format!(
                "terrain world size must be finite and > 0, got {world_size_x}"
            ));
        }
        if !world_size_z.is_finite() || world_size_z <= 0.0 {
            return Err(format!(
                "terrain world size Z must be finite and > 0, got {world_size_z}"
            ));
        }
        let want = (grid_n + 1) * (grid_n + 1);
        if heights.len() != want {
            return Err(format!(
                "terrain needs {want} heights, got {}",
                heights.len()
            ));
        }
        if let Some(bad) = heights.iter().position(|h| !h.is_finite()) {
            return Err(format!("terrain height {bad} is not finite"));
        }
        Ok(Self {
            grid_n,
            world_size: world_size_x,
            world_size_z,
            heights,
        })
    }

    pub fn grid_n(&self) -> usize {
        self.grid_n
    }

    pub fn world_size(&self) -> f32 {
        self.world_size
    }

    pub fn world_size_x(&self) -> f32 {
        self.world_size
    }

    pub fn world_size_z(&self) -> f32 {
        self.world_size_z
    }

    pub fn world_extent(&self) -> (f32, f32) {
        (self.world_size, self.world_size_z)
    }

    pub fn heights(&self) -> &[f32] {
        &self.heights
    }

    /// Half the side length along X (and Z for square fields).
    pub fn half_extent(&self) -> f32 {
        self.world_size * 0.5
    }

    pub fn half_extent_x(&self) -> f32 {
        self.world_size * 0.5
    }

    pub fn half_extent_z(&self) -> f32 {
        self.world_size_z * 0.5
    }

    pub fn height_at(&self, x: f32, z: f32) -> f32 {
        if self.world_size == self.world_size_z {
            sample_terrain_height(&self.heights, self.grid_n, self.world_size, x, z)
        } else {
            sample_terrain_height_rect(
                &self.heights,
                self.grid_n,
                self.world_size,
                self.world_size_z,
                x,
                z,
            )
        }
    }

    /// Whether `(x, z)` lies on the field.
    pub fn contains_xz(&self, x: f32, z: f32) -> bool {
        let half_x = self.half_extent_x();
        let half_z = self.half_extent_z();
        (-half_x..=half_x).contains(&x) && (-half_z..=half_z).contains(&z)
    }
}

/// Tuning shared by both backends.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PhysicsSettings {
    /// Vertical gravity in m/s^2 (negative is down).
    pub gravity_y: f32,
    /// Bodies are clamped to `[-half + margin, half - margin]` on x and z while a heightfield
    /// is present (fallback: all bodies; engine: capsules).
    pub edge_margin_m: f32,
    /// A grounded body snaps down to ground at most this far below its base.
    pub snap_down_m: f32,
    /// A body more than this far above the ground stops counting as grounded.
    pub unground_gap_m: f32,
}

impl Default for PhysicsSettings {
    fn default() -> Self {
        Self {
            gravity_y: -9.81,
            edge_margin_m: 0.0,
            snap_down_m: 0.45,
            unground_gap_m: 0.18,
        }
    }
}

/// Handle to a body inside one [`PhysicsWorld`]. Ids are dense spawn-order indices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BodyId(u32);

impl BodyId {
    pub fn index(self) -> usize {
        self.0 as usize
    }

    /// The id of the `index`-th spawned body.
    pub fn from_index(index: usize) -> Self {
        Self(u32::try_from(index).expect("more than u32::MAX physics bodies"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BodyShape {
    Box {
        half_extents: Vec3,
    },
    /// Upright (y-axis) capsule: a cylinder of `2 * half_height` capped by two hemispheres.
    Capsule {
        half_height: f32,
        radius: f32,
    },
}

impl BodyShape {
    /// Distance from the base point to the centre of mass in the upright pose.
    pub fn base_offset(&self) -> f32 {
        match *self {
            BodyShape::Box { half_extents } => half_extents[1],
            BodyShape::Capsule {
                half_height,
                radius,
            } => half_height + radius,
        }
    }
}

/// Snapshot of one body after the last step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BodyState {
    pub shape: BodyShape,
    pub mass_kg: f32,
    /// Bottom-centre point in the upright pose (`center - [0, base_offset, 0]`).
    pub base: Vec3,
    pub center: Vec3,
    /// Orientation quaternion `[x, y, z, w]`.
    pub rotation: [f32; 4],
    pub linvel: Vec3,
    pub angvel: Vec3,
    pub grounded: bool,
}

/// Gameplay-authored state written into a body before a step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BodyDrive {
    pub base: Vec3,
    pub linvel: Vec3,
    /// Whether the body may snap down this step. Pass `false` on the tick a jump starts.
    pub grounded: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ContactBody {
    Terrain,
    Body(BodyId),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RayHit {
    /// Distance along the normalized ray direction.
    pub toi: f32,
    pub point: Vec3,
    pub normal: Vec3,
    pub hit: ContactBody,
}

/// One touching pair, ordered so that `a < b`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContactReport {
    pub a: ContactBody,
    pub b: ContactBody,
    /// Unit contact normal pointing from `a` towards `b`.
    pub normal: Vec3,
    /// Impulse applied to `b` by `a` during the last step, in N*s.
    pub impulse: Vec3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhysicsBackend {
    KinematicFallback,
    Engine,
}

/// Replaceable physics world used by the playable runtime.
///
/// Implementations must be deterministic: identical call sequences give bit-identical
/// [`PhysicsWorld::snapshot_hash`] values.
pub trait PhysicsWorld: Send + Sync {
    fn backend(&self) -> PhysicsBackend;

    /// Installs `terrain` as the static ground, replacing any earlier heightfield.
    fn add_heightfield(&mut self, terrain: &TerrainField);

    /// Spawns a free dynamic box whose bottom face centre is at `base`.
    fn spawn_dynamic_box(&mut self, base: Vec3, half_extents: Vec3, mass_kg: f32) -> BodyId;

    /// Spawns an upright character capsule whose lowest point is at `base`.
    fn spawn_dynamic_capsule(
        &mut self,
        base: Vec3,
        half_height: f32,
        radius: f32,
        mass_kg: f32,
    ) -> BodyId;

    fn body_count(&self) -> usize;

    fn body_state(&self, id: BodyId) -> Option<BodyState>;

    /// Overwrites a body's base position, linear velocity and grounded flag. Returns `false`
    /// for an unknown id.
    fn drive_body(&mut self, id: BodyId, drive: BodyDrive) -> bool;

    /// Advances the world by `dt` seconds.
    fn step(&mut self, dt: f32);

    /// First hit along `dir` (normalized internally) within `max_toi` metres.
    fn raycast(
        &self,
        origin: Vec3,
        dir: Vec3,
        max_toi: f32,
        exclude: Option<BodyId>,
    ) -> Option<RayHit>;

    /// Touching pairs after the last step, sorted by `(a, b)`.
    fn contacts(&self) -> Vec<ContactReport>;

    /// FNV-1a 64 over every body's pose, velocities and grounded flag in id order.
    fn snapshot_hash(&self) -> u64;
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

#[derive(Clone, Copy)]
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(FNV_OFFSET)
    }

    fn bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(FNV_PRIME);
        }
    }

    fn f32s(&mut self, values: &[f32]) {
        for v in values {
            self.bytes(&v.to_bits().to_le_bytes());
        }
    }

    fn state(&mut self, s: &BodyState) {
        self.f32s(&s.center);
        self.f32s(&s.rotation);
        self.f32s(&s.linvel);
        self.f32s(&s.angvel);
        self.bytes(&[u8::from(s.grounded)]);
    }
}

fn normalize(v: Vec3) -> Option<Vec3> {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    (len.is_finite() && len > 1e-12).then(|| [v[0] / len, v[1] / len, v[2] / len])
}

fn upright_center(base: Vec3, offset: f32) -> Vec3 {
    [base[0], base[1] + offset, base[2]]
}

/// World-edge clamp bounds `((lo_x, hi_x), (lo_z, hi_z))`, written exactly as the runner's
/// `-WORLD_HALF + 2.0` / `WORLD_HALF - 2.0` on square fields.
fn edge_bounds(terrain: &TerrainField, margin: f32) -> ((f32, f32), (f32, f32)) {
    let axis = |half: f32| {
        let lo = -half + margin;
        let hi = half - margin;
        if lo <= hi { (lo, hi) } else { (0.0, 0.0) }
    };
    (axis(terrain.half_extent_x()), axis(terrain.half_extent_z()))
}

/// Upward unit normal of the terrain triangle under `(x, z)`.
fn terrain_triangle_normal(t: &TerrainField, x: f32, z: f32) -> Vec3 {
    let n = t.grid_n;
    let cell_x = t.world_size / n as f32;
    let cell_z = t.world_size_z / n as f32;
    let half_x = t.half_extent_x();
    let half_z = t.half_extent_z();
    let fx = ((x + half_x) / cell_x).clamp(0.0, (n as f32) - 1e-4);
    let fz = ((z + half_z) / cell_z).clamp(0.0, (n as f32) - 1e-4);
    let ix = (fx.floor() as usize).min(n - 1);
    let iz = (fz.floor() as usize).min(n - 1);
    let vx = n + 1;
    let h = |c: usize, r: usize| t.heights[r * vx + c];
    let (dhx, dhz) = if (fx - ix as f32) + (fz - iz as f32) <= 1.0 {
        (h(ix + 1, iz) - h(ix, iz), h(ix, iz + 1) - h(ix, iz))
    } else {
        (
            h(ix + 1, iz + 1) - h(ix, iz + 1),
            h(ix + 1, iz + 1) - h(ix + 1, iz),
        )
    };
    if cell_x == cell_z {
        normalize([-dhx, cell_x, -dhz]).unwrap_or([0.0, 1.0, 0.0])
    } else {
        normalize([-dhx * cell_z, cell_x * cell_z, -dhz * cell_x]).unwrap_or([0.0, 1.0, 0.0])
    }
}

// ---------------------------------------------------------------------------------------------
// Kinematic fallback
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct FallbackBody {
    shape: BodyShape,
    mass_kg: f32,
    base: Vec3,
    linvel: Vec3,
    grounded: bool,
    /// Downward velocity cancelled by the ground in the last step (for contact impulses).
    ground_dv: f32,
}

impl FallbackBody {
    fn state(&self) -> BodyState {
        BodyState {
            shape: self.shape,
            mass_kg: self.mass_kg,
            base: self.base,
            center: upright_center(self.base, self.shape.base_offset()),
            rotation: [0.0, 0.0, 0.0, 1.0],
            linvel: self.linvel,
            angvel: [0.0; 3],
            grounded: self.grounded,
        }
    }
}

/// The runner's original column integrator behind the [`PhysicsWorld`] trait.
///
/// Every body is a vertical column standing on its base point: gravity, explicit Euler,
/// world-edge clamp, then barycentric ground resolution with step-down snapping. Bodies
/// ignore each other and only the heightfield answers ray casts. With the
/// runner's settings the per-body update is exactly the code that lived inline in
/// `PlayableGame::step` (with `PlayableGame::physics_settings`), so the default game
/// replays bit-for-bit.
#[derive(Clone, Debug)]
pub struct KinematicFallback {
    settings: PhysicsSettings,
    terrain: Option<TerrainField>,
    bodies: Vec<FallbackBody>,
}

impl KinematicFallback {
    pub fn new(settings: PhysicsSettings) -> Self {
        Self {
            settings,
            terrain: None,
            bodies: Vec::new(),
        }
    }

    pub fn settings(&self) -> &PhysicsSettings {
        &self.settings
    }

    fn spawn(&mut self, base: Vec3, shape: BodyShape, mass_kg: f32) -> BodyId {
        let id = BodyId::from_index(self.bodies.len());
        let grounded = self
            .terrain
            .as_ref()
            .is_some_and(|t| base[1] <= t.height_at(base[0], base[2]));
        self.bodies.push(FallbackBody {
            shape,
            mass_kg,
            base,
            linvel: [0.0; 3],
            grounded,
            ground_dv: 0.0,
        });
        id
    }

    fn step_body(
        b: &mut FallbackBody,
        terrain: Option<&TerrainField>,
        s: &PhysicsSettings,
        dt: f32,
    ) {
        // `b.grounded` is the runner's `was_grounded && !jumped`: a jump clears it first.
        let was_grounded = b.grounded;
        b.ground_dv = 0.0;
        b.linvel[1] += s.gravity_y * dt;
        let Some(t) = terrain else {
            b.base[0] += b.linvel[0] * dt;
            b.base[1] += b.linvel[1] * dt;
            b.base[2] += b.linvel[2] * dt;
            b.grounded = false;
            return;
        };
        let ((lo_x, hi_x), (lo_z, hi_z)) = edge_bounds(t, s.edge_margin_m);
        b.base[0] = (b.base[0] + b.linvel[0] * dt).clamp(lo_x, hi_x);
        b.base[1] += b.linvel[1] * dt;
        b.base[2] = (b.base[2] + b.linvel[2] * dt).clamp(lo_z, hi_z);

        let ground_y = t.height_at(b.base[0], b.base[2]);
        if b.base[1] <= ground_y {
            b.base[1] = ground_y;
            if b.linvel[1] < 0.0 {
                b.ground_dv = -b.linvel[1];
                b.linvel[1] = 0.0;
            }
            b.grounded = true;
        } else if was_grounded && b.base[1] - ground_y <= s.snap_down_m {
            b.base[1] = ground_y;
            b.ground_dv = -b.linvel[1];
            b.linvel[1] = 0.0;
            b.grounded = true;
        } else if b.base[1] - ground_y > s.unground_gap_m {
            b.grounded = false;
        }
    }

    /// Marches the ray in quarter-cell steps, then bisects the first sign change.
    fn raycast_terrain(t: &TerrainField, origin: Vec3, dir: Vec3, max_toi: f32) -> Option<RayHit> {
        let above = |s: f32| {
            let p = [
                origin[0] + dir[0] * s,
                origin[1] + dir[1] * s,
                origin[2] + dir[2] * s,
            ];
            (p[1] - t.height_at(p[0], p[2]), t.contains_xz(p[0], p[2]))
        };
        let (d0, inside0) = above(0.0);
        if inside0 && d0 <= 0.0 {
            return Some(Self::terrain_hit(t, origin, dir, 0.0));
        }
        let ds = t.world_size.min(t.world_size_z) / t.grid_n as f32 * 0.25;
        let mut s0 = 0.0_f32;
        while s0 < max_toi {
            let s1 = (s0 + ds).min(max_toi);
            let (d1, inside1) = above(s1);
            if inside1 && d1 <= 0.0 {
                let (mut lo, mut hi) = (s0, s1);
                for _ in 0..48 {
                    let mid = 0.5 * (lo + hi);
                    if above(mid).0 > 0.0 {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                return Some(Self::terrain_hit(t, origin, dir, hi));
            }
            s0 = s1;
        }
        None
    }

    fn terrain_hit(t: &TerrainField, origin: Vec3, dir: Vec3, toi: f32) -> RayHit {
        let point = [
            origin[0] + dir[0] * toi,
            origin[1] + dir[1] * toi,
            origin[2] + dir[2] * toi,
        ];
        RayHit {
            toi,
            point,
            normal: terrain_triangle_normal(t, point[0], point[2]),
            hit: ContactBody::Terrain,
        }
    }
}

impl PhysicsWorld for KinematicFallback {
    fn backend(&self) -> PhysicsBackend {
        PhysicsBackend::KinematicFallback
    }

    fn add_heightfield(&mut self, terrain: &TerrainField) {
        self.terrain = Some(terrain.clone());
    }

    fn spawn_dynamic_box(&mut self, base: Vec3, half_extents: Vec3, mass_kg: f32) -> BodyId {
        self.spawn(base, BodyShape::Box { half_extents }, mass_kg)
    }

    fn spawn_dynamic_capsule(
        &mut self,
        base: Vec3,
        half_height: f32,
        radius: f32,
        mass_kg: f32,
    ) -> BodyId {
        self.spawn(
            base,
            BodyShape::Capsule {
                half_height,
                radius,
            },
            mass_kg,
        )
    }

    fn body_count(&self) -> usize {
        self.bodies.len()
    }

    fn body_state(&self, id: BodyId) -> Option<BodyState> {
        self.bodies.get(id.index()).map(FallbackBody::state)
    }

    fn drive_body(&mut self, id: BodyId, drive: BodyDrive) -> bool {
        let Some(b) = self.bodies.get_mut(id.index()) else {
            return false;
        };
        b.base = drive.base;
        b.linvel = drive.linvel;
        b.grounded = drive.grounded;
        true
    }

    fn step(&mut self, dt: f32) {
        let terrain = self.terrain.as_ref();
        for b in &mut self.bodies {
            Self::step_body(b, terrain, &self.settings, dt);
        }
    }

    fn raycast(
        &self,
        origin: Vec3,
        dir: Vec3,
        max_toi: f32,
        _exclude: Option<BodyId>,
    ) -> Option<RayHit> {
        let t = self.terrain.as_ref()?;
        let dir = normalize(dir)?;
        if !(max_toi.is_finite() && max_toi >= 0.0) || origin.iter().any(|v| !v.is_finite()) {
            return None;
        }
        Self::raycast_terrain(t, origin, dir, max_toi)
    }

    fn contacts(&self) -> Vec<ContactReport> {
        let Some(t) = self.terrain.as_ref() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (i, b) in self.bodies.iter().enumerate() {
            if b.base[1] > t.height_at(b.base[0], b.base[2]) {
                continue;
            }
            // Ground pushes the body up: normal from terrain (a) towards the body (b).
            let normal = terrain_triangle_normal(t, b.base[0], b.base[2]);
            out.push(ContactReport {
                a: ContactBody::Terrain,
                b: ContactBody::Body(BodyId::from_index(i)),
                normal,
                impulse: [0.0, b.mass_kg * b.ground_dv, 0.0],
            });
        }
        out.sort_by_key(|c| (c.a, c.b));
        out
    }

    fn snapshot_hash(&self) -> u64 {
        let mut h = Fnv::new();
        for b in &self.bodies {
            h.state(&b.state());
        }
        h.0
    }
}

// ---------------------------------------------------------------------------------------------
// Our own engine
// ---------------------------------------------------------------------------------------------

/// Friction of character capsules. Low so the runner's own velocity model keeps control,
/// non-zero so an idle character holds position on moderate slopes.
const CHARACTER_FRICTION: f32 = 0.3;
const PROP_FRICTION: f32 = 0.7;
const TERRAIN_FRICTION: f32 = 0.8;
/// A character whose capsule is within this gap of tangent ground counts as grounded.
const GROUND_CONTACT_EPS_M: f32 = 0.02;
/// Ground normals flatter than this (cos 78 degrees) are walls, not floors.
const MIN_FLOOR_NORMAL_Y: f32 = 0.2;
/// Into so many steps of the engine one of ours is divided. A box that lands at 9 m/s is 10 cm deep in the
/// ground for one frame if it is a single one, and less than 4 cm with two.
const PARTS: u8 = 2;
/// The axes that a character may not turn about: all three.
const UPRIGHT: u32 = 8 | 16 | 32;
/// What the ground has instead of the number of a body.
const GROUND: u64 = u64::MAX;

#[derive(Clone, Copy, Debug)]
struct EngineBody {
    /// Nothing if the engine refused it, such as a box without a size.
    own: Option<EngineId>,
    shape: BodyShape,
    mass_kg: f32,
    grounded: bool,
}

/// Our own engine behind the [`PhysicsWorld`] trait.
///
/// It gives the same bits on every computer. After each step, capsules (characters) are clamped to the
/// world edge, probed with a downward ray, lifted out of the ground if they sank below it, and snapped
/// onto tangent ground when they were grounded and the ground is within
/// [`PhysicsSettings::snap_down_m`]. Ray casts see everything where it is at that moment.
#[derive(Clone, Debug)]
pub struct EnginePhysicsWorld {
    world: World,
    settings: PhysicsSettings,
    terrain: Option<(TerrainField, EngineId)>,
    bodies: Vec<EngineBody>,
    /// What touched at the end of the last step, with what they pushed in all of it.
    contacts: Vec<ContactReport>,
}

fn point(v: Vec3) -> Point {
    Point::from_array(v)
}

fn upright(at: Vec3) -> Pose {
    Pose::new(point(at), Quat::IDENTITY)
}

impl EnginePhysicsWorld {
    /// Refuses gravity that is not a number.
    pub fn new(settings: PhysicsSettings) -> Result<Self, String> {
        let config = Config {
            gravity: Point::new(0.0, settings.gravity_y, 0.0),
            ..Config::default()
        };
        Ok(Self {
            world: World::new(config).map_err(|e| e.to_string())?,
            settings,
            terrain: None,
            bodies: Vec::new(),
            contacts: Vec::new(),
        })
    }

    pub fn settings(&self) -> &PhysicsSettings {
        &self.settings
    }

    fn insert(&mut self, base: Vec3, shape: BodyShape, mass_kg: f32) -> BodyId {
        let id = BodyId::from_index(self.bodies.len());
        let own = self.add(id, base, shape, mass_kg).ok();
        self.bodies.push(EngineBody {
            own,
            shape,
            mass_kg,
            grounded: false,
        });
        id
    }

    fn add(
        &mut self,
        id: BodyId,
        base: Vec3,
        shape: BodyShape,
        mass_kg: f32,
    ) -> Result<EngineId, Error> {
        let stands = matches!(shape, BodyShape::Capsule { .. });
        let body = NewBody {
            kind: Kind::Dynamic,
            pose: upright(upright_center(base, shape.base_offset())),
            locked: if stands { UPRIGHT } else { 0 },
            may_sleep: !stands,
            bullet: true,
            user: u64::from(id.0),
            ..NewBody::default()
        };
        let (shape, friction) = match shape {
            BodyShape::Box { half_extents } => {
                let hull = Hull::cube(point(half_extents))?;
                (Shape::Hull(hull.into()), PROP_FRICTION)
            }
            BodyShape::Capsule {
                half_height,
                radius,
            } => {
                let up = Point::Y * half_height;
                let capsule = Capsule {
                    a: -up,
                    b: up,
                    radius,
                };
                (Shape::Capsule(capsule), CHARACTER_FRICTION)
            }
        };
        self.add_with(&body, shape, friction, Weight::Mass(mass_kg))
    }

    fn add_with(
        &mut self,
        body: &NewBody,
        shape: Shape,
        friction: f32,
        weight: Weight,
    ) -> Result<EngineId, Error> {
        let collider = NewCollider {
            weight,
            material: Material {
                friction,
                bounce: 0.0,
                ..Material::default()
            },
            ..NewCollider::new(shape)
        };
        let own = self.world.add_bodies(&[(body.clone(), &[collider])])?;
        own.first().copied().ok_or(Error::Unknown)
    }

    /// Whose place in the engine this is.
    fn who(&self, index: u32) -> ContactBody {
        match self.world.space().bodies[index as usize].user {
            GROUND => ContactBody::Terrain,
            user => ContactBody::Body(BodyId(user as u32)),
        }
    }

    fn own(&self, id: BodyId) -> Option<EngineId> {
        self.bodies.get(id.index())?.own
    }

    /// What touches now, with what they pushed in the last step of the engine.
    fn touching(&self) -> Vec<ContactReport> {
        let mut out = Vec::new();
        for own in self.bodies.iter().filter_map(|body| body.own) {
            for contact in self.world.contacts_of(own) {
                let Some(manifold) = contact.manifolds().first() else {
                    continue;
                };
                // The engine's normal points from the first to the second, and the load is on the second.
                let normal = manifold.normal.to_array();
                let impulse = contact.load(self.world.config().substeps).to_array();
                let [c1, c2] = contact.bodies.map(|body| self.who(body));
                // Each contact is with both of its bodies.
                if contact.bodies[usize::from(c1 <= c2)] as usize != own.index() {
                    continue;
                }
                let (a, b, normal, impulse) = if c1 <= c2 {
                    (c1, c2, normal, impulse)
                } else {
                    (c2, c1, normal.map(|v| -v), impulse.map(|v| -v))
                };
                out.push(ContactReport {
                    a,
                    b,
                    normal,
                    impulse,
                });
            }
        }
        out.sort_by_key(|c| (c.a, c.b));
        out
    }

    /// Clamp, probe and snap one character capsule after the step.
    fn settle_character(&mut self, index: usize, own: EngineId) -> Result<(), Error> {
        let body = self.bodies[index];
        let BodyShape::Capsule { radius, .. } = body.shape else {
            return Ok(());
        };
        let offset = body.shape.base_offset();
        let now = self.world.body(own).ok_or(Error::Unknown)?;
        let (mut center, mut linvel) = (now.pose.at, now.velocity);

        if let Some((terrain, _)) = &self.terrain {
            let ((lo_x, hi_x), (lo_z, hi_z)) = edge_bounds(terrain, self.settings.edge_margin_m);
            center.x = center.x.clamp(lo_x, hi_x);
            center.z = center.z.clamp(lo_z, hi_z);
        }

        let reach = offset + self.settings.snap_down_m + 1.0;
        let others = |_, c: &bodies::collider::Collider| c.body as usize != own.index();
        let found = self.world.space().ray(center, -Point::Y, reach, others);
        let mut grounded = body.grounded;
        match found.map(|found| found.hit) {
            Some(hit) if hit.normal.y >= MIN_FLOOR_NORMAL_Y => {
                // A sphere resting on a plane with normal n sits r/n.y - r above it along -y.
                let rest_gap = radius * (1.0 / hit.normal.y - 1.0);
                let gap = hit.part - offset - rest_gap;
                if gap < 0.0 {
                    // Sunk below tangent ground (fast uphill running): lift out, like a
                    // character controller, instead of waiting for soft contact correction.
                    center.y -= gap;
                    linvel.y = linvel.y.max(0.0);
                    grounded = true;
                } else if gap <= GROUND_CONTACT_EPS_M {
                    grounded = true;
                } else if body.grounded && gap <= self.settings.snap_down_m {
                    // Like the kinematic runner: a grounded character follows crests and
                    // downhill runs instead of launching off them. Jumps clear `grounded`.
                    center.y -= gap;
                    linvel.y = 0.0;
                    grounded = true;
                } else if gap > self.settings.unground_gap_m {
                    grounded = false;
                }
            }
            _ => grounded = false,
        }

        let (at, velocity) = (now.pose.at, now.velocity);
        if at != center {
            (self.world).set_pose(own, Pose::new(center, Quat::IDENTITY))?;
        }
        if velocity != linvel {
            self.world.set_velocity(own, linvel, Point::ZERO)?;
        }
        self.bodies[index].grounded = grounded;
        Ok(())
    }
}

fn ground(terrain: &TerrainField) -> Result<Shape, ShapeError> {
    // Both have rows along +z and columns along +x.
    let size = Point::new(terrain.world_size, 1.0, terrain.world_size_z);
    let height = Height::new(&terrain.heights, terrain.grid_n + 1, size)?;
    Ok(Shape::Height(height.into()))
}

impl PhysicsWorld for EnginePhysicsWorld {
    fn backend(&self) -> PhysicsBackend {
        PhysicsBackend::Engine
    }

    fn add_heightfield(&mut self, terrain: &TerrainField) {
        if let Some((_, old)) = self.terrain.take() {
            let _ = self.world.remove_body(old);
        }
        let body = NewBody {
            user: GROUND,
            ..NewBody::default()
        };
        let own = ground(terrain)
            .map_err(Error::from)
            .and_then(|shape| self.add_with(&body, shape, TERRAIN_FRICTION, Weight::Density(0.0)));
        self.terrain = own.ok().map(|own| (terrain.clone(), own));
    }

    fn spawn_dynamic_box(&mut self, base: Vec3, half_extents: Vec3, mass_kg: f32) -> BodyId {
        self.insert(base, BodyShape::Box { half_extents }, mass_kg)
    }

    fn spawn_dynamic_capsule(
        &mut self,
        base: Vec3,
        half_height: f32,
        radius: f32,
        mass_kg: f32,
    ) -> BodyId {
        self.insert(
            base,
            BodyShape::Capsule {
                half_height,
                radius,
            },
            mass_kg,
        )
    }

    fn body_count(&self) -> usize {
        self.bodies.len()
    }

    fn body_state(&self, id: BodyId) -> Option<BodyState> {
        let body = self.bodies.get(id.index())?;
        let now = self.world.body(body.own?)?;
        let center = now.pose.at.to_array();
        let r = now.pose.turn;
        Some(BodyState {
            shape: body.shape,
            mass_kg: body.mass_kg,
            base: [center[0], center[1] - body.shape.base_offset(), center[2]],
            center,
            rotation: [r.x, r.y, r.z, r.w],
            linvel: now.velocity.to_array(),
            angvel: now.spin.to_array(),
            grounded: body.grounded,
        })
    }

    fn drive_body(&mut self, id: BodyId, drive: BodyDrive) -> bool {
        let Some(now) = self.own(id).and_then(|own| self.world.body(own)) else {
            return false;
        };
        let (turn, spin) = (now.pose.turn, now.spin);
        let body = &mut self.bodies[id.index()];
        let Some(own) = body.own else {
            return false;
        };
        let center = point(upright_center(drive.base, body.shape.base_offset()));
        let done = (self.world.set_pose(own, Pose::new(center, turn)))
            .and_then(|()| self.world.set_velocity(own, point(drive.linvel), spin));
        if done.is_ok() {
            body.grounded = drive.grounded;
        }
        done.is_ok()
    }

    fn step(&mut self, dt: f32) {
        if !(dt.is_finite() && dt > 0.0) {
            return;
        }
        let mut before: Vec<ContactReport> = Vec::new();
        for _ in 0..PARTS {
            if self.world.step(dt / f32::from(PARTS)).is_err() {
                return;
            }
            let mut now = self.touching();
            for contact in &mut now {
                let pair = (contact.a, contact.b);
                if let Ok(same) = before.binary_search_by_key(&pair, |c| (c.a, c.b)) {
                    for (sum, more) in contact.impulse.iter_mut().zip(before[same].impulse) {
                        *sum += more;
                    }
                }
            }
            before = now;
        }
        self.contacts = before;
        for i in 0..self.bodies.len() {
            let Some(own) = self.bodies[i].own else {
                continue;
            };
            match self.bodies[i].shape {
                BodyShape::Capsule { .. } => {
                    let _ = self.settle_character(i, own);
                }
                BodyShape::Box { .. } => {
                    self.bodies[i].grounded = self.world.contacts_of(own).any(|contact| {
                        let of = contact.bodies.map(|body| self.who(body));
                        of.contains(&ContactBody::Terrain)
                    });
                }
            }
        }
    }

    fn raycast(
        &self,
        origin: Vec3,
        dir: Vec3,
        max_toi: f32,
        exclude: Option<BodyId>,
    ) -> Option<RayHit> {
        let dir = normalize(dir)?;
        if !(max_toi.is_finite() && max_toi >= 0.0) || origin.iter().any(|v| !v.is_finite()) {
            return None;
        }
        let not = exclude.and_then(|id| self.own(id)).map(EngineId::index);
        let space = self.world.space();
        let found = space.ray(point(origin), point(dir), max_toi, |_, collider| {
            Some(collider.body as usize) != not
        })?;
        Some(RayHit {
            toi: found.hit.part,
            point: found.hit.point.to_array(),
            normal: found.hit.normal.to_array(),
            hit: self.who(space.colliders[found.collider as usize].body),
        })
    }

    fn contacts(&self) -> Vec<ContactReport> {
        self.contacts.clone()
    }

    fn snapshot_hash(&self) -> u64 {
        let mut h = Fnv::new();
        for i in 0..self.bodies.len() {
            if let Some(s) = self.body_state(BodyId::from_index(i)) {
                h.state(&s);
            }
        }
        h.0
    }
}
