//! Coupled rigid-body (`rigid_body`) and soft-body (`soft_body`) physics sandbox bridge.
//!
//! Runs deterministic coupled simulations with per-step energy/contact telemetry, exports final
//! rigid-body and soft-body anchor poses as [`live_link::level::LevelEntity`] snapshots, computes
//! a deterministic SHA-256 replay hash over quantized state, and publishes canonical JSON to
//! [`asset_db::AssetDb`] at `physics://sandbox/<scene>/report.json`.

use std::collections::BTreeMap;

use crate::capability_pipeline::default_rigid_settings;
use crate::json_escape;
use asset_db::{AssetDb, AssetId, AssetKind, Sha256Hasher};
use live_link::level::{LevelEntity, LevelEntityKind, PlayableLevel};
use rigid_body::body::{BodyDesc, BodyId};
use rigid_body::rapier_backend::RigidBackend;
use rigid_body::step::World as PhysicsWorld;
use rigid_body::{Quat as RbQuat, Vec3 as RbVec3};
use soft_body::{
    ClothMatParams, NedoExecMode, NedoSoftBodyBackend, NedoSoftBodyConfig, NedoSoftBodyProblem,
};

pub const MIN_SANDBOX_STEPS: usize = 1;
pub const MAX_SANDBOX_STEPS: usize = 2_000;
pub const MIN_SANDBOX_DT_SEC: f32 = 1e-4;
pub const MAX_SANDBOX_DT_SEC: f32 = 0.05;
pub const MAX_SANDBOX_GRAVITY_ABS: f32 = 1_000.0;
pub const MIN_RIGID_BODY_COUNT: usize = 1;
pub const MAX_RIGID_BODY_COUNT: usize = 64;
pub const MIN_CLOTH_GRID_N: usize = 2;
pub const MAX_CLOTH_GRID_N: usize = 32;
pub const MAX_SCENE_NAME_LEN: usize = 64;

const RIGID_BOX_HALF_EXTENT: f64 = 0.35;
const RIGID_BOX_MASS_KG: f64 = 2.0;
const RIGID_STACK_MAX_ROWS: usize = 4;
const RIGID_STACK_COL_SPACING: f64 = 1.25;
const RIGID_STACK_ROW_GAP: f64 = 0.04;
const CLOTH_SIZE_M: f32 = 1.2;
const CLOTH_TOTAL_MASS_KG: f32 = 1.0;
const CLOTH_BEND_STIFFNESS: f32 = 0.5;
const QUANT_SCALE: f64 = 1_000_000.0;
const REPORT_SCHEMA_VERSION: &str = "broadsword.physics_sandbox.report/v1";

/// Configuration for a coupled rigid-body and soft-body sandbox run.
#[derive(Debug, Clone, PartialEq)]
pub struct PhysicsSandboxConfig {
    pub scene_name: String,
    pub steps: usize,
    pub dt_sec: f32,
    pub gravity_y: f32,
    pub rigid_body_count: usize,
    pub cloth_grid_n: usize,
}

impl Default for PhysicsSandboxConfig {
    fn default() -> Self {
        Self {
            scene_name: "default_sandbox".to_owned(),
            steps: 30,
            dt_sec: 1.0 / 60.0,
            gravity_y: -9.81,
            rigid_body_count: 3,
            cloth_grid_n: 6,
        }
    }
}

impl PhysicsSandboxConfig {
    /// Fail-closed validation of scene name, timestep bounds, gravity finiteness, and sizes.
    pub fn validate(&self) -> Result<(), String> {
        validate_scene_name(&self.scene_name)?;
        if !(MIN_SANDBOX_STEPS..=MAX_SANDBOX_STEPS).contains(&self.steps) {
            return Err(format!(
                "steps {} out of range [{MIN_SANDBOX_STEPS}, {MAX_SANDBOX_STEPS}]",
                self.steps
            ));
        }
        if !self.dt_sec.is_finite()
            || !(MIN_SANDBOX_DT_SEC..=MAX_SANDBOX_DT_SEC).contains(&self.dt_sec)
        {
            return Err(format!(
                "dt_sec {} must be finite and in [{MIN_SANDBOX_DT_SEC}, {MAX_SANDBOX_DT_SEC}]",
                self.dt_sec
            ));
        }
        if !self.gravity_y.is_finite() || self.gravity_y.abs() > MAX_SANDBOX_GRAVITY_ABS {
            return Err(format!(
                "gravity_y {} must be finite and within [-{MAX_SANDBOX_GRAVITY_ABS}, {MAX_SANDBOX_GRAVITY_ABS}]",
                self.gravity_y
            ));
        }
        if !(MIN_RIGID_BODY_COUNT..=MAX_RIGID_BODY_COUNT).contains(&self.rigid_body_count) {
            return Err(format!(
                "rigid_body_count {} out of range [{MIN_RIGID_BODY_COUNT}, {MAX_RIGID_BODY_COUNT}]",
                self.rigid_body_count
            ));
        }
        if !(MIN_CLOTH_GRID_N..=MAX_CLOTH_GRID_N).contains(&self.cloth_grid_n) {
            return Err(format!(
                "cloth_grid_n {} out of range [{MIN_CLOTH_GRID_N}, {MAX_CLOTH_GRID_N}]",
                self.cloth_grid_n
            ));
        }
        Ok(())
    }
}

/// Per-body pose and velocity snapshot captured at a simulation step.
#[derive(Debug, Clone, PartialEq)]
pub struct RigidBodySample {
    pub body_index: usize,
    pub position: [f64; 3],
    pub linear_velocity: [f64; 3],
    pub angular_velocity: [f64; 3],
    pub orientation: [f64; 4],
}

/// Per-step telemetry across both the rigid-body and soft-body solvers.
#[derive(Debug, Clone, PartialEq)]
pub struct SandboxStepTelemetry {
    pub step: usize,
    pub sim_time_sec: f64,
    pub rigid_bodies: Vec<RigidBodySample>,
    pub rigid_manifold_count: usize,
    pub rigid_contact_count: usize,
    pub rigid_kinetic_energy: f64,
    pub rigid_potential_energy: f64,
    pub soft_centroid: [f64; 3],
    pub soft_aabb_min: [f64; 3],
    pub soft_aabb_max: [f64; 3],
    pub soft_kinetic_energy: f64,
    pub soft_potential_energy: f64,
    pub soft_solver_initial_energy: f64,
    pub soft_solver_final_energy: f64,
    pub soft_max_penetration: f64,
    pub coupled_contact_count: usize,
    pub total_energy: f64,
}

/// Completed sandbox simulation report, snapshots, replay digest, and AssetDb record metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct PhysicsSandboxReport {
    pub scene_name: String,
    pub asset_uri: String,
    pub asset_id: AssetId,
    pub replay_sha256: String,
    pub steps_executed: usize,
    pub initial_rigid_mean_y: f64,
    pub final_rigid_mean_y: f64,
    pub initial_soft_centroid_y: f64,
    pub final_soft_centroid_y: f64,
    pub total_coupled_contacts: usize,
    pub telemetry: Vec<SandboxStepTelemetry>,
    pub entities: Vec<LevelEntity>,
    pub report_json: String,
}

/// Returns the canonical `AssetDb` URI for a sandbox scene report.
pub fn sandbox_report_uri(scene_name: &str) -> String {
    format!("physics://sandbox/{scene_name}/report.json")
}

/// Runs a coupled deterministic rigid-body + soft-body sandbox simulation and publishes its
/// canonical JSON report and replay SHA-256 to `db`.
pub fn run_physics_sandbox(
    cfg: &PhysicsSandboxConfig,
    db: &mut AssetDb,
) -> Result<PhysicsSandboxReport, String> {
    cfg.validate()?;

    let dt_f64 = f64::from(cfg.dt_sec);
    let gravity_y_f64 = f64::from(cfg.gravity_y);

    // 1. Initialize deterministic rigid-body world (`BuiltinPgs` oracle).
    let mut settings = default_rigid_settings()?;
    settings.rigid31_max_steps = settings
        .rigid31_max_steps
        .max(u64::try_from(cfg.steps).map_err(|_| "step count overflow".to_owned())?);
    let mut world = PhysicsWorld::with_backend(
        settings,
        RbVec3::new(0.0, gravity_y_f64, 0.0),
        RigidBackend::BuiltinPgs,
    )
    .map_err(|e| format!("failed to create rigid world: {e}"))?;

    let mut ground = BodyDesc::static_plane(RbVec3::Y, 0.0);
    ground.friction = 0.6;
    ground.restitution = 0.1;
    world
        .add_body(&ground)
        .map_err(|e| format!("failed to add ground plane: {e}"))?;

    let body_ids = spawn_rigid_stacks(&mut world, cfg.rigid_body_count)?;
    let initial_rigid_mean_y = mean_rigid_y(&world, &body_ids)?;

    // 2. Initialize deterministic CPU soft-body cloth simulation above the rigid stacks.
    let max_rows = cfg.rigid_body_count.min(RIGID_STACK_MAX_ROWS);
    let box_step_y = 2.0 * RIGID_BOX_HALF_EXTENT + RIGID_STACK_ROW_GAP;
    let stack_top_y =
        0.8 + (max_rows.saturating_sub(1) as f64) * box_step_y + RIGID_BOX_HALF_EXTENT;
    let cloth_height_y = (stack_top_y + 0.65) as f32;

    let cloth_problem = NedoSoftBodyProblem::cloth_grid(
        cfg.cloth_grid_n,
        cfg.cloth_grid_n,
        CLOTH_SIZE_M,
        CLOTH_SIZE_M,
        cloth_height_y,
        CLOTH_TOTAL_MASS_KG,
        ClothMatParams::default(),
        CLOTH_BEND_STIFFNESS,
        true,
    );
    let inv_masses = cloth_problem.inv_mass.clone();
    let soft_cfg = NedoSoftBodyConfig {
        dt: cfg.dt_sec,
        substeps: 1,
        gravity: [0.0, cfg.gravity_y, 0.0],
        ground_y: Some(0.0),
        dat_planar_clamp: true,
        ..NedoSoftBodyConfig::default()
    };
    let mut soft_backend = NedoSoftBodyBackend::new(cloth_problem, soft_cfg, NedoExecMode::Cpu)
        .map_err(|e| format!("failed to create soft-body backend: {e}"))?;

    let init_bounds = compute_cloth_bounds(soft_backend.positions())?;
    let initial_soft_centroid_y = init_bounds.centroid[1];

    // 3. Step both solvers with rigid-to-cloth contact coupling and record per-step telemetry.
    let mut telemetry = Vec::with_capacity(cfg.steps);
    let mut total_coupled_contacts = 0usize;
    let mut sim_time_sec = 0.0_f64;

    for step in 1..=cfg.steps {
        world
            .step(dt_f64)
            .map_err(|e| format!("rigid-body step {step} failed: {e}"))?;
        let soft_report = soft_backend
            .step_frame()
            .map_err(|e| format!("soft-body step {step} failed: {e}"))?;

        if !soft_report.initial_energy.is_finite()
            || !soft_report.final_energy.is_finite()
            || !soft_report.max_penetration.is_finite()
        {
            return Err(format!(
                "non-finite soft-body report energy/penetration at step {step}"
            ));
        }

        let coupled_contacts =
            couple_cloth_with_rigid_boxes(&world, &body_ids, &mut soft_backend, &inv_masses)?;
        total_coupled_contacts += coupled_contacts;
        sim_time_sec += dt_f64;

        let (rigid_samples, rigid_ke, rigid_pe) =
            collect_rigid_telemetry(&world, &body_ids, gravity_y_f64, step)?;
        let soft_bounds = compute_cloth_bounds(soft_backend.positions())?;
        let (soft_ke, soft_pe) = compute_cloth_energy(
            soft_backend.positions(),
            soft_backend.velocities(),
            &inv_masses,
            gravity_y_f64,
            step,
        )?;

        let rigid_manifold_count = world.contacts.manifolds.len();
        let rigid_contact_count: usize = world
            .contacts
            .manifolds
            .iter()
            .map(|m| usize::from(m.point_count))
            .sum();

        let total_energy = rigid_ke + rigid_pe + soft_ke + soft_pe;
        if !total_energy.is_finite() {
            return Err(format!("non-finite total energy at step {step}"));
        }

        telemetry.push(SandboxStepTelemetry {
            step,
            sim_time_sec: norm_zero_f64(sim_time_sec),
            rigid_bodies: rigid_samples,
            rigid_manifold_count,
            rigid_contact_count,
            rigid_kinetic_energy: norm_zero_f64(rigid_ke),
            rigid_potential_energy: norm_zero_f64(rigid_pe),
            soft_centroid: soft_bounds.centroid,
            soft_aabb_min: soft_bounds.aabb_min,
            soft_aabb_max: soft_bounds.aabb_max,
            soft_kinetic_energy: norm_zero_f64(soft_ke),
            soft_potential_energy: norm_zero_f64(soft_pe),
            soft_solver_initial_energy: norm_zero_f64(soft_report.initial_energy),
            soft_solver_final_energy: norm_zero_f64(soft_report.final_energy),
            soft_max_penetration: norm_zero_f64(f64::from(soft_report.max_penetration)),
            coupled_contact_count: coupled_contacts,
            total_energy: norm_zero_f64(total_energy),
        });
    }

    let final_step = telemetry
        .last()
        .ok_or_else(|| "sandbox completed with zero telemetry steps".to_owned())?;
    let final_rigid_mean_y = mean_rigid_y(&world, &body_ids)?;
    let final_soft_centroid_y = final_step.soft_centroid[1];

    // 4. Convert final rigid-body and soft-body anchor poses into validated LevelEntity snapshots.
    let entities = build_level_entities(
        &cfg.scene_name,
        cfg.cloth_grid_n,
        &final_step.rigid_bodies,
        soft_backend.positions(),
        soft_backend.velocities(),
        final_step.soft_centroid,
    )?;

    // 5. Compute deterministic SHA-256 replay hash over quantized config + final state.
    let replay_sha256 = compute_replay_hash(
        cfg,
        final_step,
        soft_backend.positions(),
        soft_backend.velocities(),
        &entities,
    )?;

    // 6. Serialize canonical JSON (no wall-clock timestamps) and publish to AssetDb.
    let report_json = format_canonical_report_json(
        cfg,
        &replay_sha256,
        initial_rigid_mean_y,
        final_rigid_mean_y,
        initial_soft_centroid_y,
        final_soft_centroid_y,
        total_coupled_contacts,
        &telemetry,
        &entities,
    )?;

    let asset_uri = sandbox_report_uri(&cfg.scene_name);
    let mut metadata = BTreeMap::new();
    metadata.insert("format".to_owned(), "application/json".to_owned());
    metadata.insert("schema".to_owned(), REPORT_SCHEMA_VERSION.to_owned());
    metadata.insert("scene_name".to_owned(), cfg.scene_name.clone());
    metadata.insert("steps".to_owned(), cfg.steps.to_string());
    metadata.insert("replay_sha256".to_owned(), replay_sha256.clone());
    metadata.insert(
        "rigid_body_count".to_owned(),
        cfg.rigid_body_count.to_string(),
    );
    metadata.insert("cloth_grid_n".to_owned(), cfg.cloth_grid_n.to_string());
    metadata.insert("entity_count".to_owned(), entities.len().to_string());

    let asset_id = db.upsert(
        asset_uri.clone(),
        AssetKind::Generic,
        report_json.as_bytes().to_vec(),
        metadata,
    );

    Ok(PhysicsSandboxReport {
        scene_name: cfg.scene_name.clone(),
        asset_uri,
        asset_id,
        replay_sha256,
        steps_executed: cfg.steps,
        initial_rigid_mean_y: norm_zero_f64(initial_rigid_mean_y),
        final_rigid_mean_y: norm_zero_f64(final_rigid_mean_y),
        initial_soft_centroid_y: norm_zero_f64(initial_soft_centroid_y),
        final_soft_centroid_y: norm_zero_f64(final_soft_centroid_y),
        total_coupled_contacts,
        telemetry,
        entities,
        report_json,
    })
}

fn validate_scene_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > MAX_SCENE_NAME_LEN {
        return Err(format!(
            "scene_name length {} out of range [1, {MAX_SCENE_NAME_LEN}]",
            name.len()
        ));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(format!(
            "scene_name '{name}' must contain only ASCII alphanumeric, '_' or '-'"
        ));
    }
    Ok(())
}

fn spawn_rigid_stacks(world: &mut PhysicsWorld, count: usize) -> Result<Vec<BodyId>, String> {
    let n_cols = count.div_ceil(RIGID_STACK_MAX_ROWS);
    let col_origin = -0.5 * (n_cols.saturating_sub(1) as f64) * RIGID_STACK_COL_SPACING;
    let row_step = 2.0 * RIGID_BOX_HALF_EXTENT + RIGID_STACK_ROW_GAP;
    let half_extents = RbVec3::splat(RIGID_BOX_HALF_EXTENT);

    let mut body_ids = Vec::with_capacity(count);
    for idx in 0..count {
        let col = idx / RIGID_STACK_MAX_ROWS;
        let row = idx % RIGID_STACK_MAX_ROWS;
        let x = col_origin + (col as f64) * RIGID_STACK_COL_SPACING;
        let y = 0.8 + (row as f64) * row_step;
        let z = if row % 2 == 1 { 0.01 } else { 0.0 };

        let mut desc = BodyDesc::dynamic_box(RIGID_BOX_MASS_KG, half_extents, RbVec3::new(x, y, z));
        desc.orientation = RbQuat::IDENTITY;
        desc.friction = 0.6;
        desc.restitution = 0.1;
        let id = world
            .add_body(&desc)
            .map_err(|e| format!("failed to add rigid body {idx}: {e}"))?;
        body_ids.push(id);
    }
    Ok(body_ids)
}

fn mean_rigid_y(world: &PhysicsWorld, body_ids: &[BodyId]) -> Result<f64, String> {
    let mut sum = 0.0_f64;
    for (idx, &id) in body_ids.iter().enumerate() {
        let body = world
            .arena
            .get(id)
            .map_err(|e| format!("failed to read rigid body {idx}: {e}"))?;
        if !body.position.y.is_finite() {
            return Err(format!("non-finite position.y on rigid body {idx}"));
        }
        sum += body.position.y;
    }
    Ok(sum / body_ids.len() as f64)
}

/// Projects any penetrating free cloth vertices out of the dynamic rigid-body box envelopes
/// (using a conservative bounding sphere around each box) and damps inward normal velocity.
fn couple_cloth_with_rigid_boxes(
    world: &PhysicsWorld,
    body_ids: &[BodyId],
    soft_backend: &mut NedoSoftBodyBackend,
    inv_masses: &[f32],
) -> Result<usize, String> {
    let contact_radius = RIGID_BOX_HALF_EXTENT + 0.02;
    let mut positions = soft_backend.positions().to_vec();
    let mut velocities = soft_backend.velocities().to_vec();
    let mut rigid_poses = Vec::with_capacity(body_ids.len());
    for &id in body_ids {
        let body = world
            .arena
            .get(id)
            .map_err(|e| format!("failed to read rigid body during coupling: {e}"))?;
        rigid_poses.push((body.position, body.linear_velocity));
    }

    let mut contacts = 0usize;
    let mut modified = false;

    for (vi, &inv_m) in inv_masses.iter().enumerate() {
        if inv_m <= 0.0 {
            continue;
        }
        let mut p = [
            f64::from(positions[vi][0]),
            f64::from(positions[vi][1]),
            f64::from(positions[vi][2]),
        ];
        let mut v = [
            f64::from(velocities[vi][0]),
            f64::from(velocities[vi][1]),
            f64::from(velocities[vi][2]),
        ];
        let mut hit_vertex = false;

        for &(rb_pos, rb_vel) in &rigid_poses {
            let dx = p[0] - rb_pos.x;
            let dy = p[1] - rb_pos.y;
            let dz = p[2] - rb_pos.z;
            let dist_sq = dx * dx + dy * dy + dz * dz;
            if dist_sq < contact_radius * contact_radius {
                let dist = dist_sq.sqrt();
                let (nx, ny, nz) = if dist > 1e-9 {
                    (dx / dist, dy / dist, dz / dist)
                } else {
                    (0.0, 1.0, 0.0)
                };
                p[0] = rb_pos.x + nx * contact_radius;
                p[1] = rb_pos.y + ny * contact_radius;
                p[2] = rb_pos.z + nz * contact_radius;

                let rel_vx = v[0] - rb_vel.x;
                let rel_vy = v[1] - rb_vel.y;
                let rel_vz = v[2] - rb_vel.z;
                let rel_vn = rel_vx * nx + rel_vy * ny + rel_vz * nz;
                if rel_vn < 0.0 {
                    v[0] -= rel_vn * nx;
                    v[1] -= rel_vn * ny;
                    v[2] -= rel_vn * nz;
                }
                contacts += 1;
                hit_vertex = true;
            }
        }

        if hit_vertex {
            let np = [p[0] as f32, p[1] as f32, p[2] as f32];
            let nv = [v[0] as f32, v[1] as f32, v[2] as f32];
            if !np.iter().all(|x| x.is_finite()) || !nv.iter().all(|x| x.is_finite()) {
                return Err(format!("non-finite coupled state for cloth vertex {vi}"));
            }
            positions[vi] = np;
            velocities[vi] = nv;
            modified = true;
        }
    }

    if modified {
        soft_backend
            .set_positions(&positions)
            .map_err(|e| format!("failed to write coupled cloth positions: {e}"))?;
        soft_backend
            .set_velocities(&velocities)
            .map_err(|e| format!("failed to write coupled cloth velocities: {e}"))?;
    }

    Ok(contacts)
}

fn collect_rigid_telemetry(
    world: &PhysicsWorld,
    body_ids: &[BodyId],
    gravity_y: f64,
    step: usize,
) -> Result<(Vec<RigidBodySample>, f64, f64), String> {
    let mut samples = Vec::with_capacity(body_ids.len());
    let mut kinetic_energy = 0.0_f64;
    let mut potential_energy = 0.0_f64;

    for (idx, &id) in body_ids.iter().enumerate() {
        let body = world
            .arena
            .get(id)
            .map_err(|e| format!("missing rigid body {idx} at step {step}: {e}"))?;
        if !body.position.is_finite()
            || !body.linear_velocity.is_finite()
            || !body.angular_velocity.is_finite()
            || !body.orientation.is_finite()
        {
            return Err(format!("non-finite rigid body {idx} state at step {step}"));
        }

        let mass = body.kind.mass();
        let inertia_local = body.kind.inertia_local();
        let w_local = body.orientation.inv_rotate_vec3(body.angular_velocity);
        let ke_lin = 0.5 * mass * body.linear_velocity.norm_sq();
        let ke_rot = 0.5
            * (inertia_local.x * w_local.x * w_local.x
                + inertia_local.y * w_local.y * w_local.y
                + inertia_local.z * w_local.z * w_local.z);
        let pe = mass * (-gravity_y) * body.position.y;
        if !ke_lin.is_finite() || !ke_rot.is_finite() || !pe.is_finite() {
            return Err(format!("non-finite rigid body {idx} energy at step {step}"));
        }

        kinetic_energy += ke_lin + ke_rot;
        potential_energy += pe;
        samples.push(RigidBodySample {
            body_index: idx,
            position: [
                norm_zero_f64(body.position.x),
                norm_zero_f64(body.position.y),
                norm_zero_f64(body.position.z),
            ],
            linear_velocity: [
                norm_zero_f64(body.linear_velocity.x),
                norm_zero_f64(body.linear_velocity.y),
                norm_zero_f64(body.linear_velocity.z),
            ],
            angular_velocity: [
                norm_zero_f64(body.angular_velocity.x),
                norm_zero_f64(body.angular_velocity.y),
                norm_zero_f64(body.angular_velocity.z),
            ],
            orientation: [
                norm_zero_f64(body.orientation.w),
                norm_zero_f64(body.orientation.x),
                norm_zero_f64(body.orientation.y),
                norm_zero_f64(body.orientation.z),
            ],
        });
    }

    Ok((samples, kinetic_energy, potential_energy))
}

struct ClothBounds {
    centroid: [f64; 3],
    aabb_min: [f64; 3],
    aabb_max: [f64; 3],
}

fn compute_cloth_bounds(positions: &[[f32; 3]]) -> Result<ClothBounds, String> {
    if positions.is_empty() {
        return Err("cloth simulation has zero vertices".to_owned());
    }
    let mut min_p = [f64::INFINITY; 3];
    let mut max_p = [f64::NEG_INFINITY; 3];
    let mut sum = [0.0_f64; 3];

    for (vi, p) in positions.iter().enumerate() {
        for axis in 0..3 {
            let v = f64::from(p[axis]);
            if !v.is_finite() {
                return Err(format!(
                    "non-finite cloth position at vertex {vi} axis {axis}"
                ));
            }
            min_p[axis] = min_p[axis].min(v);
            max_p[axis] = max_p[axis].max(v);
            sum[axis] += v;
        }
    }

    let inv_n = 1.0 / positions.len() as f64;
    let centroid = [
        norm_zero_f64(sum[0] * inv_n),
        norm_zero_f64(sum[1] * inv_n),
        norm_zero_f64(sum[2] * inv_n),
    ];
    Ok(ClothBounds {
        centroid,
        aabb_min: [
            norm_zero_f64(min_p[0]),
            norm_zero_f64(min_p[1]),
            norm_zero_f64(min_p[2]),
        ],
        aabb_max: [
            norm_zero_f64(max_p[0]),
            norm_zero_f64(max_p[1]),
            norm_zero_f64(max_p[2]),
        ],
    })
}

fn compute_cloth_energy(
    positions: &[[f32; 3]],
    velocities: &[[f32; 3]],
    inv_masses: &[f32],
    gravity_y: f64,
    step: usize,
) -> Result<(f64, f64), String> {
    if positions.len() != velocities.len() || positions.len() != inv_masses.len() {
        return Err("cloth buffer length mismatch".to_owned());
    }
    let mut ke = 0.0_f64;
    let mut pe = 0.0_f64;
    for vi in 0..positions.len() {
        let inv_m = f64::from(inv_masses[vi]);
        if !inv_m.is_finite() {
            return Err(format!(
                "non-finite cloth inv_mass at vertex {vi} step {step}"
            ));
        }
        let p = positions[vi];
        let v = velocities[vi];
        if !p.iter().all(|x| x.is_finite()) || !v.iter().all(|x| x.is_finite()) {
            return Err(format!("non-finite cloth vertex {vi} state at step {step}"));
        }
        if inv_m <= 0.0 {
            continue;
        }
        let m = 1.0 / inv_m;
        let speed_sq = f64::from(v[0]) * f64::from(v[0])
            + f64::from(v[1]) * f64::from(v[1])
            + f64::from(v[2]) * f64::from(v[2]);
        ke += 0.5 * m * speed_sq;
        pe += m * (-gravity_y) * f64::from(p[1]);
    }
    if !ke.is_finite() || !pe.is_finite() {
        return Err(format!("non-finite cloth energy at step {step}"));
    }
    Ok((ke, pe))
}

fn build_level_entities(
    scene_name: &str,
    cloth_grid_n: usize,
    rigid_bodies: &[RigidBodySample],
    cloth_positions: &[[f32; 3]],
    cloth_velocities: &[[f32; 3]],
    cloth_centroid: [f64; 3],
) -> Result<Vec<LevelEntity>, String> {
    let mut entities = Vec::with_capacity(rigid_bodies.len() + 5);
    for rb in rigid_bodies {
        let q = rb.orientation;
        let siny = 2.0 * (q[0] * q[2] - q[1] * q[3]);
        let cosy = 1.0 - 2.0 * (q[1] * q[1] + q[2] * q[2]);
        let yaw = siny.atan2(cosy) as f32;
        let vx = rb.linear_velocity[0];
        let vy = rb.linear_velocity[1];
        let vz = rb.linear_velocity[2];
        let speed = (vx * vx + vy * vy + vz * vz).sqrt() as f32;
        entities.push(LevelEntity {
            id: 1 + rb.body_index as u64,
            name: format!("rigid_{}", rb.body_index),
            kind: LevelEntityKind::Prop,
            pos: [
                norm_zero_f32(rb.position[0] as f32),
                norm_zero_f32(rb.position[1] as f32),
                norm_zero_f32(rb.position[2] as f32),
            ],
            yaw: norm_zero_f32(yaw),
            speed: norm_zero_f32(speed),
        });
    }

    let n = cloth_grid_n;
    let anchors: [(&str, usize); 4] = [
        ("cloth_pin_nw", 0),
        ("cloth_pin_ne", n - 1),
        ("cloth_free_sw", (n - 1) * n),
        ("cloth_free_se", n * n - 1),
    ];
    for (offset, (label, vi)) in anchors.iter().enumerate() {
        let p = cloth_positions[*vi];
        let v = cloth_velocities[*vi];
        let speed = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        entities.push(LevelEntity {
            id: 1_000 + offset as u64,
            name: (*label).to_owned(),
            kind: LevelEntityKind::Prop,
            pos: [
                norm_zero_f32(p[0]),
                norm_zero_f32(p[1]),
                norm_zero_f32(p[2]),
            ],
            yaw: 0.0,
            speed: norm_zero_f32(speed),
        });
    }

    let mut mean_speed_sq_sum = 0.0_f64;
    for v in cloth_velocities {
        mean_speed_sq_sum += f64::from(v[0]) * f64::from(v[0])
            + f64::from(v[1]) * f64::from(v[1])
            + f64::from(v[2]) * f64::from(v[2]);
    }
    let centroid_speed = (mean_speed_sq_sum / cloth_velocities.len().max(1) as f64).sqrt() as f32;
    entities.push(LevelEntity {
        id: 1_004,
        name: "cloth_centroid".to_owned(),
        kind: LevelEntityKind::Prop,
        pos: [
            norm_zero_f32(cloth_centroid[0] as f32),
            norm_zero_f32(cloth_centroid[1] as f32),
            norm_zero_f32(cloth_centroid[2] as f32),
        ],
        yaw: 0.0,
        speed: norm_zero_f32(centroid_speed),
    });

    // Validate through PlayableLevel to enforce live_link::level invariants.
    let mut level = PlayableLevel::new(scene_name);
    level.entities = entities;
    level
        .validate()
        .map_err(|e| format!("invalid LevelEntity snapshot: {e}"))?;
    Ok(level.entities)
}

fn compute_replay_hash(
    cfg: &PhysicsSandboxConfig,
    final_step: &SandboxStepTelemetry,
    cloth_positions: &[[f32; 3]],
    cloth_velocities: &[[f32; 3]],
    entities: &[LevelEntity],
) -> Result<String, String> {
    let mut h = Sha256Hasher::new();
    h.update(REPORT_SCHEMA_VERSION.as_bytes());
    h.update(&[0u8]);
    h.update(cfg.scene_name.as_bytes());
    h.update(&[0u8]);
    h.update(&(cfg.steps as u64).to_le_bytes());
    h.update(&quantize_f64(f64::from(cfg.dt_sec))?.to_le_bytes());
    h.update(&quantize_f64(f64::from(cfg.gravity_y))?.to_le_bytes());
    h.update(&(cfg.rigid_body_count as u64).to_le_bytes());
    h.update(&(cfg.cloth_grid_n as u64).to_le_bytes());

    h.update(&(final_step.rigid_bodies.len() as u64).to_le_bytes());
    for rb in &final_step.rigid_bodies {
        h.update(&(rb.body_index as u64).to_le_bytes());
        hash_vec3(&mut h, rb.position)?;
        hash_vec3(&mut h, rb.linear_velocity)?;
        hash_vec3(&mut h, rb.angular_velocity)?;
        for c in rb.orientation {
            h.update(&quantize_f64(c)?.to_le_bytes());
        }
    }

    h.update(&(cloth_positions.len() as u64).to_le_bytes());
    for (p, v) in cloth_positions.iter().zip(cloth_velocities.iter()) {
        hash_vec3(&mut h, [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])])?;
        hash_vec3(&mut h, [f64::from(v[0]), f64::from(v[1]), f64::from(v[2])])?;
    }

    h.update(&(entities.len() as u64).to_le_bytes());
    for e in entities {
        h.update(&e.id.to_le_bytes());
        h.update(e.name.as_bytes());
        h.update(&[0u8]);
        h.update(e.kind.as_str().as_bytes());
        h.update(&[0u8]);
        hash_vec3(
            &mut h,
            [
                f64::from(e.pos[0]),
                f64::from(e.pos[1]),
                f64::from(e.pos[2]),
            ],
        )?;
        h.update(&quantize_f64(f64::from(e.yaw))?.to_le_bytes());
        h.update(&quantize_f64(f64::from(e.speed))?.to_le_bytes());
    }

    Ok(hex_encode_lower(&h.finalize()))
}

fn hash_vec3(hasher: &mut Sha256Hasher, v: [f64; 3]) -> Result<(), String> {
    for c in v {
        hasher.update(&quantize_f64(c)?.to_le_bytes());
    }
    Ok(())
}

fn quantize_f64(v: f64) -> Result<i64, String> {
    if !v.is_finite() {
        return Err("cannot quantize non-finite value for replay hash".to_owned());
    }
    let scaled = norm_zero_f64(v) * QUANT_SCALE;
    if !scaled.is_finite() || scaled < (i64::MIN as f64) || scaled >= (i64::MAX as f64) {
        return Err(format!("value {v} overflows fixed-point quantization"));
    }
    let rounded = scaled.round();
    Ok(if rounded == 0.0 { 0 } else { rounded as i64 })
}

fn hex_encode_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[inline]
fn norm_zero_f64(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

#[inline]
fn norm_zero_f32(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

#[allow(clippy::too_many_arguments)]
fn format_canonical_report_json(
    cfg: &PhysicsSandboxConfig,
    replay_sha256: &str,
    initial_rigid_mean_y: f64,
    final_rigid_mean_y: f64,
    initial_soft_centroid_y: f64,
    final_soft_centroid_y: f64,
    total_coupled_contacts: usize,
    telemetry: &[SandboxStepTelemetry],
    entities: &[LevelEntity],
) -> Result<String, String> {
    let mut out = String::new();
    out.push('{');
    out.push_str(&format!(
        "\"schema\":{},",
        json_escape(REPORT_SCHEMA_VERSION)
    ));
    out.push_str(&format!("\"scene_name\":{},", json_escape(&cfg.scene_name)));
    out.push_str(&format!("\"replay_sha256\":\"{replay_sha256}\","));
    out.push_str(&format!(
        "\"config\":{{\"steps\":{},\"dt_sec\":{:.6},\"gravity_y\":{:.6},\"rigid_body_count\":{},\"cloth_grid_n\":{}}},",
        cfg.steps,
        norm_zero_f64(f64::from(cfg.dt_sec)),
        norm_zero_f64(f64::from(cfg.gravity_y)),
        cfg.rigid_body_count,
        cfg.cloth_grid_n,
    ));
    out.push_str(&format!(
        "\"summary\":{{\"initial_rigid_mean_y\":{:.6},\"final_rigid_mean_y\":{:.6},\"initial_soft_centroid_y\":{:.6},\"final_soft_centroid_y\":{:.6},\"total_coupled_contacts\":{}}},",
        norm_zero_f64(initial_rigid_mean_y),
        norm_zero_f64(final_rigid_mean_y),
        norm_zero_f64(initial_soft_centroid_y),
        norm_zero_f64(final_soft_centroid_y),
        total_coupled_contacts,
    ));

    out.push_str("\"telemetry\":[");
    for (ti, t) in telemetry.iter().enumerate() {
        if ti > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"step\":{},\"sim_time_sec\":{:.6},\"rigid_manifold_count\":{},\"rigid_contact_count\":{},\"coupled_contact_count\":{},\"rigid_ke\":{:.6},\"rigid_pe\":{:.6},\"soft_ke\":{:.6},\"soft_pe\":{:.6},\"soft_solver_final_energy\":{:.6},\"total_energy\":{:.6},\"soft_centroid\":[{:.6},{:.6},{:.6}],\"soft_aabb_min\":[{:.6},{:.6},{:.6}],\"soft_aabb_max\":[{:.6},{:.6},{:.6}],\"rigid_bodies\":[",
            t.step,
            t.sim_time_sec,
            t.rigid_manifold_count,
            t.rigid_contact_count,
            t.coupled_contact_count,
            t.rigid_kinetic_energy,
            t.rigid_potential_energy,
            t.soft_kinetic_energy,
            t.soft_potential_energy,
            t.soft_solver_final_energy,
            t.total_energy,
            t.soft_centroid[0],
            t.soft_centroid[1],
            t.soft_centroid[2],
            t.soft_aabb_min[0],
            t.soft_aabb_min[1],
            t.soft_aabb_min[2],
            t.soft_aabb_max[0],
            t.soft_aabb_max[1],
            t.soft_aabb_max[2],
        ));
        for (ri, rb) in t.rigid_bodies.iter().enumerate() {
            if ri > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{{\"id\":{},\"pos\":[{:.6},{:.6},{:.6}],\"vel\":[{:.6},{:.6},{:.6}]}}",
                rb.body_index,
                rb.position[0],
                rb.position[1],
                rb.position[2],
                rb.linear_velocity[0],
                rb.linear_velocity[1],
                rb.linear_velocity[2],
            ));
        }
        out.push_str("]}");
    }
    out.push_str("],\"entities\":[");
    for (ei, e) in entities.iter().enumerate() {
        if ei > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"id\":{},\"name\":{},\"kind\":{},\"pos\":[{:.6},{:.6},{:.6}],\"yaw\":{:.6},\"speed\":{:.6}}}",
            e.id,
            json_escape(&e.name),
            json_escape(e.kind.as_str()),
            e.pos[0],
            e.pos[1],
            e.pos[2],
            e.yaw,
            e.speed,
        ));
    }
    out.push_str("]}");
    Ok(out)
}
