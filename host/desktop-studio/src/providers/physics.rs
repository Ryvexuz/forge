//! `physics.rigid_body` (`rigid_bodies`, `builtin_pgs`) and `physics.soft_body` (`pure_xpbd`, `nedo_soft_body`).

use agent_api::{
    AgentError, CapabilityContract, CapabilityOutcome, CapabilityProvider, ContractParameter,
    OutputFieldSpec, OutputShapeSpec, ProviderRegistry, ValidatedParams,
};
use asset_db::AssetId;
use live_link::{GameRigidBodyDesc, LengthUnit, UpAxis};
use rigid_body::body::BodyDesc;
use rigid_body::step::RigidBackend;
use rigid_body::settings::Rigid31Settings;
use rigid_body::step::World as PhysicsWorld;
use rigid_body::{Quat as RbQuat, Vec3 as RbVec3};
use soft_body::{
    ClothMatParams, NedoExecMode, NedoSoftBodyBackend, NedoSoftBodyConfig, NedoSoftBodyProblem,
    NedoSoftBodyReport, SoftBodyConfig,
};

use super::contract_from_registry;

pub fn register(reg: &mut ProviderRegistry) {
    reg.register(Box::new(RigidBodyProvider::new("builtin_pgs")))
        .expect("register physics.rigid_body/builtin_pgs");
    reg.register(Box::new(RigidBodyProvider::new("rigid_bodies")))
        .expect("register physics.rigid_body/rigid_bodies");
    reg.register(Box::new(PureXpbdProvider::new()))
        .expect("register physics.soft_body/pure_xpbd");
    reg.register(Box::new(NedoSoftBodyProvider::new()))
        .expect("register physics.soft_body/nedo_soft_body");
}

pub fn default_rigid_settings() -> Result<Rigid31Settings, String> {
    const RIGID_TOML: &str = "\
rigid31_box_count = 1000
rigid31_step_seconds = \"0.008333333333333333\"
rigid31_settle_steps = 2400
rigid31_observe_steps = 4800
rigid31_max_penetration_edges = \"0.01\"
rigid31_max_centre_drift_edges = \"0.05\"
rigid31_max_linear_speed = \"0.01\"
rigid31_max_angular_speed = \"0.01\"
rigid31_numeric_relative_tolerance = \"1e-10\"
rigid31_numeric_absolute_tolerance = \"1e-12\"
rigid31_fixture_dir = \"tests/fixtures\"
rigid31_artifact_subdir = \"node31-acceptance\"
rigid31_max_root_search_levels = 12
rigid31_max_bodies = 4096
rigid31_max_pairs = 65536
rigid31_max_joints = 2048
rigid31_max_steps = 20000
rigid31_max_input_bytes = 4194304
rigid31_max_output_bytes = 2147483648
rigid31_max_gjk_iterations = 64
rigid31_max_epa_iterations = 64
rigid31_max_epa_faces = 512
rigid31_solver_velocity_iterations = 24
rigid31_solver_position_iterations = 8
rigid31_probe_timeout_seconds = 60
rigid31_mass_min = \"1e-6\"
rigid31_mass_max = \"1e9\"
rigid31_inertia_min = \"1e-15\"
rigid31_inertia_max = \"1e18\"
rigid31_extent_min = \"1e-4\"
rigid31_extent_max = \"1e4\"
rigid31_coord_abs_max = \"1e6\"
rigid31_vel_abs_max = \"1e4\"
rigid31_ang_vel_abs_max = \"1e4\"
rigid31_dt_min = \"1e-6\"
rigid31_dt_max = \"0.1\"
rigid31_gravity_abs_max = \"1e3\"
rigid31_restitution_min = \"0.0\"
rigid31_restitution_max = \"1.0\"
rigid31_friction_min = \"0.0\"
rigid31_friction_max = \"10.0\"
";
    Rigid31Settings::parse_toml(RIGID_TOML).map_err(|e| e.to_string())
}

#[derive(Debug, Clone)]
pub struct RigidBodySimOutcome {
    pub steps: usize,
    pub initial_y_m: f64,
    pub final_y_m: f64,
    pub final_vy_m_s: f64,
    pub mass_kg: f64,
}

/// Steps a real `rigid_body::World` under Y-up gravity with a static ground box and dynamic CAD body
/// using `RigidBackend::BuiltinPgs`.
pub fn execute_real_rigid_body_sim(
    desc: &GameRigidBodyDesc,
    initial_height_m: f64,
    steps: usize,
    dt_s: f64,
) -> Result<RigidBodySimOutcome, String> {
    execute_real_rigid_body_sim_with_backend(
        desc,
        initial_height_m,
        steps,
        dt_s,
        RigidBackend::BuiltinPgs,
    )
}

/// Steps a real `rigid_body::World` under Y-up gravity using a selectable [`RigidBackend`]
/// (`BuiltinPgs` or `Bodies`).
pub fn execute_real_rigid_body_sim_with_backend(
    desc: &GameRigidBodyDesc,
    initial_height_m: f64,
    steps: usize,
    dt_s: f64,
    backend: RigidBackend,
) -> Result<RigidBodySimOutcome, String> {
    let grav = UpAxis::YUp.gravity_m_s2();
    let mut world = PhysicsWorld::with_backend(
        default_rigid_settings()?,
        RbVec3::new(grav[0], grav[1], grav[2]),
        backend,
    )
    .map_err(|e| e.to_string())?;

    let ground = BodyDesc::static_box(RbVec3::new(25.0, 0.5, 25.0), RbVec3::new(0.0, -0.5, 0.0));
    world.add_body(&ground).map_err(|e| e.to_string())?;

    let half_extents = RbVec3::new(
        desc.half_extents_m[0],
        desc.half_extents_m[1],
        desc.half_extents_m[2],
    );
    let mut dyn_desc = BodyDesc::dynamic_box(
        desc.mass_kg,
        half_extents,
        RbVec3::new(0.0, initial_height_m, 0.0),
    );
    dyn_desc.orientation = RbQuat::IDENTITY;
    dyn_desc.friction = desc.friction_coeff;
    dyn_desc.restitution = desc.restitution_coeff;
    let body_id = world.add_body(&dyn_desc).map_err(|e| e.to_string())?;

    for _ in 0..steps {
        world.step(dt_s).map_err(|e| e.to_string())?;
    }

    let body = world.arena.get(body_id).map_err(|e| e.to_string())?;
    Ok(RigidBodySimOutcome {
        steps,
        initial_y_m: initial_height_m,
        final_y_m: body.position.y,
        final_vy_m_s: body.linear_velocity.y,
        mass_kg: body.kind.mass(),
    })
}

/// Steps an opt-in `soft_body::NedoSoftBodyBackend` cloth simulation frame without altering
/// `SoftBodyConfig::default()` or `SoftBodyConfig::pure_xpbd_profile()`.
pub fn execute_real_soft_body_nedo(
    nx: usize,
    ny: usize,
    mode: NedoExecMode,
) -> Result<NedoSoftBodyReport, String> {
    let problem = NedoSoftBodyProblem::cloth_grid(
        nx,
        ny,
        1.0,
        1.0,
        1.2,
        1.0,
        ClothMatParams::default(),
        0.5,
        true,
    );
    let cfg = NedoSoftBodyConfig::default();
    let mut backend =
        NedoSoftBodyBackend::new(problem, cfg, mode).map_err(|e| e.to_string())?;
    backend.step_frame().map_err(|e| e.to_string())
}

pub struct RigidBodyProvider {
    backend_id: &'static str,
    contract: CapabilityContract,
}

impl RigidBodyProvider {
    pub fn new(backend_id: &'static str) -> Self {
        let contract = contract_from_registry(
            "physics.rigid_body",
            backend_id,
            &["step_drop"],
            vec![
                ContractParameter::uint_clamped(
                    "steps",
                    "Simulation step count (clamped 1..=5000)",
                    20,
                    1,
                    5_000,
                ),
                ContractParameter::float_positive_clamped(
                    "dt_s",
                    "Fixed timestep in seconds (must be finite > 0, clamped 1e-5..=0.1)",
                    1.0 / 60.0,
                    1e-5,
                    0.1,
                ),
                ContractParameter::float_finite(
                    "drop_height_m",
                    "Initial Y-up drop height in meters (must be finite)",
                    1.5,
                ),
            ],
            OutputShapeSpec::backend_report(
                vec![
                    OutputFieldSpec::new("steps", "f64", "Executed simulation steps"),
                    OutputFieldSpec::new("initial_y_m", "f64", "Initial Y coordinate (m)"),
                    OutputFieldSpec::new("final_y_m", "f64", "Final Y coordinate (m)"),
                    OutputFieldSpec::new("final_vy_m_s", "f64", "Final vertical velocity (m/s)"),
                    OutputFieldSpec::new("mass_kg", "f64", "Dynamic body mass (kg)"),
                ],
                vec![OutputFieldSpec::new("solver", "string", "RigidBackend enum name")],
                false,
            ),
            &[
                "reject_unknown_keys",
                "reject_wrong_types",
                "reject_non_finite_floats",
                "reject_non_positive_dt",
            ],
        );
        Self {
            backend_id,
            contract,
        }
    }
}

impl CapabilityProvider for RigidBodyProvider {
    fn capability_id(&self) -> &'static str {
        "physics.rigid_body"
    }

    fn backend_id(&self) -> &'static str {
        self.backend_id
    }

    fn contract(&self) -> &CapabilityContract {
        &self.contract
    }

    fn execute(&self, params: &ValidatedParams) -> Result<CapabilityOutcome, AgentError> {
        let steps = params.req_usize("steps")?;
        let dt_s = params.req_f64("dt_s")?;
        let drop_height_m = params.req_f64("drop_height_m")?;
        let rb_backend = if self.backend_id == "rigid_bodies" {
            RigidBackend::Bodies
        } else {
            RigidBackend::BuiltinPgs
        };
        let body = GameRigidBodyDesc {
            part_id: "stage6_box".into(),
            source_asset: AssetId(0),
            unit: LengthUnit::Meters,
            up_axis: UpAxis::YUp,
            mass_kg: 12.0,
            center_of_mass: [0.0, 0.0, 0.0],
            half_extents_m: [0.25, 0.25, 0.25],
            inertia_diag: [0.5, 0.5, 0.5],
            inertia_off_diag: [0.0, 0.0, 0.0],
            friction_coeff: 0.6,
            restitution_coeff: 0.2,
            yield_strength_pa: 2.5e8,
            fem_safety_factor: None,
            mesh_triangles: 12,
        };
        let outcome =
            execute_real_rigid_body_sim_with_backend(&body, drop_height_m, steps, dt_s, rb_backend)
                .map_err(AgentError::ValidationFailed)?;

        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.metrics.insert("steps".into(), outcome.steps as f64);
        out.metrics
            .insert("initial_y_m".into(), outcome.initial_y_m);
        out.metrics.insert("final_y_m".into(), outcome.final_y_m);
        out.metrics
            .insert("final_vy_m_s".into(), outcome.final_vy_m_s);
        out.metrics.insert("mass_kg".into(), outcome.mass_kg);
        out.details
            .insert("solver".into(), format!("{rb_backend:?}"));
        Ok(out)
    }
}

pub struct NedoSoftBodyProvider {
    contract: CapabilityContract,
}

impl NedoSoftBodyProvider {
    pub fn new() -> Self {
        let contract = contract_from_registry(
            "physics.soft_body",
            "nedo_soft_body",
            &["step_frame"],
            vec![
                ContractParameter::uint_clamped(
                    "nx",
                    "Cloth grid X vertex count (clamped 2..=24)",
                    6,
                    2,
                    24,
                ),
                ContractParameter::uint_clamped(
                    "ny",
                    "Cloth grid Y vertex count (clamped 2..=24)",
                    6,
                    2,
                    24,
                ),
            ],
            OutputShapeSpec::backend_report(
                vec![
                    OutputFieldSpec::new("substeps_run", "f64", "Substeps executed"),
                    OutputFieldSpec::new("initial_energy", "f64", "Initial cloth energy"),
                    OutputFieldSpec::new("final_energy", "f64", "Final cloth energy"),
                    OutputFieldSpec::new("initial_grad_rms", "f64", "Initial gradient RMS"),
                    OutputFieldSpec::new("final_grad_rms", "f64", "Final gradient RMS"),
                ],
                vec![OutputFieldSpec::new(
                    "tier_label",
                    "string",
                    "Execution tier label (e.g. cpu:fp32)",
                )],
                false,
            ),
            &[
                "reject_unknown_keys",
                "reject_wrong_types",
                "opt_in_narrow_domain_pilot",
            ],
        );
        Self { contract }
    }
}

impl Default for NedoSoftBodyProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityProvider for NedoSoftBodyProvider {
    fn capability_id(&self) -> &'static str {
        "physics.soft_body"
    }

    fn backend_id(&self) -> &'static str {
        "nedo_soft_body"
    }

    fn contract(&self) -> &CapabilityContract {
        &self.contract
    }

    fn execute(&self, params: &ValidatedParams) -> Result<CapabilityOutcome, AgentError> {
        let nx = params.req_usize("nx")?;
        let ny = params.req_usize("ny")?;
        let report =
            execute_real_soft_body_nedo(nx, ny, NedoExecMode::Cpu).map_err(AgentError::ValidationFailed)?;

        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.metrics
            .insert("substeps_run".into(), report.substeps_run as f64);
        out.metrics
            .insert("initial_energy".into(), report.initial_energy);
        out.metrics
            .insert("final_energy".into(), report.final_energy);
        out.metrics
            .insert("initial_grad_rms".into(), f64::from(report.initial_grad_rms));
        out.metrics
            .insert("final_grad_rms".into(), f64::from(report.final_grad_rms));
        out.details.insert("tier_label".into(), report.tier_label);
        out.is_software_fallback = report.is_software_fallback;
        out.backend_label = report.backend_label;
        Ok(out)
    }
}

pub struct PureXpbdProvider {
    contract: CapabilityContract,
}

impl PureXpbdProvider {
    pub fn new() -> Self {
        let contract = contract_from_registry(
            "physics.soft_body",
            "pure_xpbd",
            &["validate_profile"],
            vec![],
            OutputShapeSpec::backend_report(
                vec![
                    OutputFieldSpec::new("default_steps", "f64", "Default XPBD steps"),
                    OutputFieldSpec::new("default_substeps", "f64", "Default XPBD substeps"),
                    OutputFieldSpec::new(
                        "pure_xpbd_ablation_disabled",
                        "f64",
                        "1.0 if post-sim ablation flags remain disabled",
                    ),
                ],
                vec![OutputFieldSpec::new(
                    "profile",
                    "string",
                    "SoftBodyConfig::pure_xpbd_profile",
                )],
                false,
            ),
            &["reject_unknown_keys"],
        );
        Self { contract }
    }
}

impl Default for PureXpbdProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityProvider for PureXpbdProvider {
    fn capability_id(&self) -> &'static str {
        "physics.soft_body"
    }

    fn backend_id(&self) -> &'static str {
        "pure_xpbd"
    }

    fn contract(&self) -> &CapabilityContract {
        &self.contract
    }

    fn execute(&self, _params: &ValidatedParams) -> Result<CapabilityOutcome, AgentError> {
        let def = SoftBodyConfig::default();
        let pure = SoftBodyConfig::pure_xpbd_profile();
        def.validate()
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        pure.validate()
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;

        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.metrics
            .insert("default_steps".into(), def.steps as f64);
        out.metrics
            .insert("default_substeps".into(), def.substeps as f64);
        out.metrics.insert(
            "pure_xpbd_ablation_disabled".into(),
            if !pure.correction_ablation.enable_final_damping_ramp
                && !pure.correction_ablation.enable_post_sim_projection
                && !pure.correction_ablation.enable_final_joint_clamp
            {
                1.0
            } else {
                0.0
            },
        );
        out.details
            .insert("profile".into(), "SoftBodyConfig::pure_xpbd_profile".into());
        Ok(out)
    }
}
