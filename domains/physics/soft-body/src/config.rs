use std::fmt::{self, Write as _};

use foundation::json::escape_json_string;

use rigid_body::PhysicsError;
use scene::character::CharacterError;

#[derive(Debug)]
pub enum SoftBodyError {
    Character(CharacterError),
    RigidBody(PhysicsError),
    InvalidConfig(&'static str),
    NonFiniteState(&'static str),
    Io(String),
}

impl fmt::Display for SoftBodyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Character(e) => write!(f, "character bundle error: {e}"),
            Self::RigidBody(e) => write!(f, "rigid-body physics error: {e}"),
            Self::InvalidConfig(msg) => write!(f, "invalid soft-body config: {msg}"),
            Self::NonFiniteState(msg) => write!(f, "non-finite simulation state: {msg}"),
            Self::Io(msg) => write!(f, "I/O error: {msg}"),
        }
    }
}

impl std::error::Error for SoftBodyError {}

impl From<CharacterError> for SoftBodyError {
    fn from(err: CharacterError) -> Self {
        Self::Character(err)
    }
}

impl From<PhysicsError> for SoftBodyError {
    fn from(err: PhysicsError) -> Self {
        Self::RigidBody(err)
    }
}

impl From<std::io::Error> for SoftBodyError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

/// Explicit ablation toggles for artificial post-solve / end-of-run corrections vs pure constitutive XPBD.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CorrectionAblationConfig {
    /// (a) Final-25% velocity damping ramp down to 0.0001 (`solver.rs`).
    pub enable_final_damping_ramp: bool,
    /// (b) 4.5 cm post-simulation multi-scale collision projection pass (`solver.rs`).
    pub enable_post_sim_projection: bool,
    /// (c) Final-pass hard joint angular limit clamp (`multibody.rs`).
    pub enable_final_joint_clamp: bool,
}

impl Default for CorrectionAblationConfig {
    fn default() -> Self {
        Self::all_enabled()
    }
}

impl CorrectionAblationConfig {
    /// Default corrected mode with all three artificial stabilization passes enabled.
    pub const fn all_enabled() -> Self {
        Self {
            enable_final_damping_ramp: true,
            enable_post_sim_projection: true,
            enable_final_joint_clamp: true,
        }
    }

    /// Pure constitutive XPBD mode with all three artificial correction passes disabled.
    pub const fn pure_xpbd() -> Self {
        Self {
            enable_final_damping_ramp: false,
            enable_post_sim_projection: false,
            enable_final_joint_clamp: false,
        }
    }
}

/// Configuration for the coupled articulated multibody + soft-tissue + cloth + hair solver.
#[derive(Debug, Clone, PartialEq)]
pub struct SoftBodyConfig {
    pub steps: usize,
    pub dt: f64,
    pub substeps: usize,
    pub gravity: [f64; 3],
    pub joint_pd_kp: f64,
    pub joint_pd_kd: f64,
    pub tissue_stretch_compliance: f64,
    pub tissue_volume_compliance: f64,
    pub tissue_pin_stiffness: f64,
    pub cloth_stretch_compliance: f64,
    pub cloth_seam_compliance: f64,
    pub cloth_bend_compliance: f64,
    pub cloth_pin_stiffness: f64,
    pub hair_bend_compliance: f64,
    pub hair_pin_stiffness: f64,
    pub hair_self_repel_margin_m: f64,
    pub skin_margin_m: f64,
    pub layer_gap_m: f64,
    pub hair_margin_m: f64,
    pub velocity_damping: f64,
    pub xpbd_constraint_iters: usize,
    pub joint_xpbd_iters: usize,
    pub correction_ablation: CorrectionAblationConfig,
}

impl Default for SoftBodyConfig {
    fn default() -> Self {
        Self {
            steps: 120,
            dt: 1.0 / 60.0,
            substeps: 4,
            gravity: [0.0, -9.81, 0.0],
            joint_pd_kp: 220.0,
            joint_pd_kd: 46.0,
            tissue_stretch_compliance: 5.0e-4,
            tissue_volume_compliance: 2.0e-5,
            tissue_pin_stiffness: 180.0,
            cloth_stretch_compliance: 1.0e-6,
            cloth_seam_compliance: 1.0e-8,
            cloth_bend_compliance: 5.0e-4,
            cloth_pin_stiffness: 240.0,
            hair_bend_compliance: 2.0e-4,
            hair_pin_stiffness: 220.0,
            hair_self_repel_margin_m: 0.0005,
            skin_margin_m: 0.0005,
            layer_gap_m: 0.0005,
            hair_margin_m: 0.0004,
            velocity_damping: 0.65,
            xpbd_constraint_iters: 3,
            joint_xpbd_iters: 4,
            correction_ablation: CorrectionAblationConfig::default(),
        }
    }
}

impl SoftBodyConfig {
    /// Pure constitutive XPBD profile (`substeps=8`, `xpbd_constraint_iters=6`, `joint_xpbd_iters=16`,
    /// artificial clamps/ramps/post-projection OFF) for physics-first simulation without post-solve hacks.
    ///
    /// Benchmark (`character_physics` 4-panel 90-step turnaround): achieves `0.0` penetration, `0.0 rad`
    /// joint violation, and `6.56e-9 m/s` max speed at ~2.82x debug (`12.08 s` vs `4.28 s`) and
    /// ~2.98x release (`7.03 s` vs `2.36 s`). Keep `Self::default()` for fast debug CI and use this
    /// profile for production solves or constitutive fidelity gates.
    pub fn pure_xpbd_profile() -> Self {
        Self {
            substeps: 8,
            xpbd_constraint_iters: 6,
            joint_xpbd_iters: 16,
            velocity_damping: 0.45,
            correction_ablation: CorrectionAblationConfig::pure_xpbd(),
            ..Self::default()
        }
    }

    pub fn validate(&self) -> Result<(), SoftBodyError> {
        if self.steps == 0 {
            return Err(SoftBodyError::InvalidConfig("steps must be > 0"));
        }
        if !self.dt.is_finite() || self.dt <= 0.0 || self.dt > 0.1 {
            return Err(SoftBodyError::InvalidConfig("dt must be in (0, 0.1]"));
        }
        if self.substeps == 0 || self.substeps > 64 {
            return Err(SoftBodyError::InvalidConfig("substeps must be in 1..=64"));
        }
        if self.gravity.iter().any(|g| !g.is_finite()) {
            return Err(SoftBodyError::InvalidConfig("gravity must be finite"));
        }
        for v in [
            self.joint_pd_kp,
            self.joint_pd_kd,
            self.tissue_stretch_compliance,
            self.tissue_volume_compliance,
            self.tissue_pin_stiffness,
            self.cloth_stretch_compliance,
            self.cloth_seam_compliance,
            self.cloth_bend_compliance,
            self.cloth_pin_stiffness,
            self.hair_bend_compliance,
            self.hair_pin_stiffness,
            self.hair_self_repel_margin_m,
            self.skin_margin_m,
            self.layer_gap_m,
            self.hair_margin_m,
        ] {
            if !v.is_finite() || v < 0.0 {
                return Err(SoftBodyError::InvalidConfig("parameters must be finite and >= 0"));
            }
        }
        if !self.velocity_damping.is_finite()
            || self.velocity_damping <= 0.0
            || self.velocity_damping > 1.0
        {
            return Err(SoftBodyError::InvalidConfig(
                "velocity_damping must be in (0, 1]",
            ));
        }
        if self.skin_margin_m < 0.0003 {
            return Err(SoftBodyError::InvalidConfig(
                "skin_margin_m must be >= 0.0003 (0.3 mm)",
            ));
        }
        if self.hair_margin_m < 0.0003 {
            return Err(SoftBodyError::InvalidConfig(
                "hair_margin_m must be >= 0.0003 (0.3 mm)",
            ));
        }
        if self.xpbd_constraint_iters == 0 || self.xpbd_constraint_iters > 32 {
            return Err(SoftBodyError::InvalidConfig(
                "xpbd_constraint_iters must be in 1..=32",
            ));
        }
        if self.joint_xpbd_iters == 0 || self.joint_xpbd_iters > 64 {
            return Err(SoftBodyError::InvalidConfig(
                "joint_xpbd_iters must be in 1..=64",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PanelPhysicsStats {
    pub panel_index: u32,
    pub max_cloth_skin_penetration_m: f64,
    pub max_hair_skin_penetration_m: f64,
    pub max_cloth_layer_inversion_m: f64,
    pub max_joint_limit_violation_rad: f64,
    pub max_vertex_speed: f64,
    pub kinetic_energy_initial: f64,
    pub kinetic_energy_final: f64,
    pub bone_count: usize,
    pub submesh_vertex_count: usize,
    pub hair_point_count: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PhysicsReport {
    pub steps: usize,
    pub dt: f64,
    pub substeps: usize,
    pub gravity: [f64; 3],
    pub max_cloth_skin_penetration_m: f64,
    pub max_hair_skin_penetration_m: f64,
    pub max_cloth_layer_inversion_m: f64,
    pub max_joint_limit_violation_rad: f64,
    pub max_vertex_speed: f64,
    pub kinetic_energy_initial: f64,
    pub kinetic_energy_final: f64,
    pub deterministic_hash: String,
    pub per_panel: Vec<PanelPhysicsStats>,
}

fn fmt_f64(v: f64) -> String {
    if v == 0.0 {
        "0.0".to_string()
    } else if v.abs() < 1e-4 || v.abs() >= 1e6 {
        format!("{v:.9e}")
    } else {
        format!("{v:.9}")
    }
}

impl PhysicsReport {
    pub fn to_json(&self) -> String {
        let mut s = String::with_capacity(1024);
        s.push_str("{\n");
        let _ = writeln!(s, "  \"steps\": {},", self.steps);
        let _ = writeln!(s, "  \"dt\": {},", fmt_f64(self.dt));
        let _ = writeln!(s, "  \"substeps\": {},", self.substeps);
        let _ = writeln!(
            s,
            "  \"gravity\": [{}, {}, {}],",
            fmt_f64(self.gravity[0]),
            fmt_f64(self.gravity[1]),
            fmt_f64(self.gravity[2])
        );
        let _ = writeln!(
            s,
            "  \"max_cloth_skin_penetration_m\": {},",
            fmt_f64(self.max_cloth_skin_penetration_m)
        );
        let _ = writeln!(
            s,
            "  \"max_hair_skin_penetration_m\": {},",
            fmt_f64(self.max_hair_skin_penetration_m)
        );
        let _ = writeln!(
            s,
            "  \"max_cloth_layer_inversion_m\": {},",
            fmt_f64(self.max_cloth_layer_inversion_m)
        );
        let _ = writeln!(
            s,
            "  \"max_joint_limit_violation_rad\": {},",
            fmt_f64(self.max_joint_limit_violation_rad)
        );
        let _ = writeln!(
            s,
            "  \"max_vertex_speed\": {},",
            fmt_f64(self.max_vertex_speed)
        );
        let _ = writeln!(
            s,
            "  \"kinetic_energy_initial\": {},",
            fmt_f64(self.kinetic_energy_initial)
        );
        let _ = writeln!(
            s,
            "  \"kinetic_energy_final\": {},",
            fmt_f64(self.kinetic_energy_final)
        );
        let _ = writeln!(
            s,
            "  \"deterministic_hash\": \"{}\",",
            escape_json_string(&self.deterministic_hash)
        );
        s.push_str("  \"per_panel\": [\n");
        for (i, p) in self.per_panel.iter().enumerate() {
            s.push_str("    {\n");
            let _ = writeln!(s, "      \"panel_index\": {},", p.panel_index);
            let _ = writeln!(
                s,
                "      \"max_cloth_skin_penetration_m\": {},",
                fmt_f64(p.max_cloth_skin_penetration_m)
            );
            let _ = writeln!(
                s,
                "      \"max_hair_skin_penetration_m\": {},",
                fmt_f64(p.max_hair_skin_penetration_m)
            );
            let _ = writeln!(
                s,
                "      \"max_cloth_layer_inversion_m\": {},",
                fmt_f64(p.max_cloth_layer_inversion_m)
            );
            let _ = writeln!(
                s,
                "      \"max_joint_limit_violation_rad\": {},",
                fmt_f64(p.max_joint_limit_violation_rad)
            );
            let _ = writeln!(
                s,
                "      \"max_vertex_speed\": {},",
                fmt_f64(p.max_vertex_speed)
            );
            let _ = writeln!(
                s,
                "      \"kinetic_energy_initial\": {},",
                fmt_f64(p.kinetic_energy_initial)
            );
            let _ = writeln!(
                s,
                "      \"kinetic_energy_final\": {},",
                fmt_f64(p.kinetic_energy_final)
            );
            let _ = writeln!(s, "      \"bone_count\": {},", p.bone_count);
            let _ = writeln!(
                s,
                "      \"submesh_vertex_count\": {},",
                p.submesh_vertex_count
            );
            let _ = writeln!(s, "      \"hair_point_count\": {}", p.hair_point_count);
            if i + 1 < self.per_panel.len() {
                s.push_str("    },\n");
            } else {
                s.push_str("    }\n");
            }
        }
        s.push_str("  ]\n");
        s.push_str("}\n");
        s
    }
}

#[cfg(test)]
mod json_escape_tests {
    use super::PhysicsReport;
    use foundation::json::{JsonValue, parse_json};

    fn report(hash: &str) -> PhysicsReport {
        PhysicsReport {
            steps: 1,
            dt: 0.5,
            substeps: 2,
            gravity: [0.0, -9.81, 0.0],
            max_cloth_skin_penetration_m: 0.0,
            max_hair_skin_penetration_m: 0.0,
            max_cloth_layer_inversion_m: 0.0,
            max_joint_limit_violation_rad: 0.0,
            max_vertex_speed: 0.0,
            kinetic_energy_initial: 0.0,
            kinetic_energy_final: 0.0,
            deterministic_hash: hash.to_owned(),
            per_panel: Vec::new(),
        }
    }

    #[test]
    fn deterministic_hash_is_escaped_json_string() {
        let json = report("294f4a06338953a4").to_json();
        assert!(
            json.contains("  \"deterministic_hash\": \"294f4a06338953a4\",\n"),
            "{json}"
        );

        let json = report("q\"b\\n\nr\rt\t\u{1}é").to_json();
        assert!(
            json.contains("  \"deterministic_hash\": \"q\\\"b\\\\n\\nr\\rt\\t\\u0001é\",\n"),
            "{json}"
        );
        let parsed = parse_json(&json).unwrap();
        assert_eq!(
            parsed.get("deterministic_hash"),
            Some(&JsonValue::String("q\"b\\n\nr\rt\t\u{1}é".to_owned()))
        );
    }
}
