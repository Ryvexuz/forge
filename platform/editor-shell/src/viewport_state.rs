//! Pure-Rust interactive viewport, camera, gizmo, material/lighting, progressive
//! accumulation, asset-watcher, and background-job state for `editor-shell` (Layer 1).

use crate::protocol::CoreValue;
use crate::services::{PropertyDescriptor, PropertyType};

/// Interactive 3D viewport rendering quality mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewportQualityMode {
    /// Fast interactive raster / 1-spp preview mode.
    #[default]
    Preview,
    /// Progressive GPU path-traced mode with OCIO ACES 2.0 display pass.
    PathTraced,
}

impl ViewportQualityMode {
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Preview => Self::PathTraced,
            Self::PathTraced => Self::Preview,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Preview => "PREVIEW",
            Self::PathTraced => "PATHTRACED",
        }
    }

    #[must_use]
    pub const fn is_path_traced(self) -> bool {
        matches!(self, Self::PathTraced)
    }
}

/// Visual AOV debug view mode for the interactive GPU viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewportAovMode {
    #[default]
    Beauty,
    Albedo,
    Normal,
}

impl ViewportAovMode {
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Beauty => Self::Albedo,
            Self::Albedo => Self::Normal,
            Self::Normal => Self::Beauty,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Beauty => "BEAUTY",
            Self::Albedo => "ALBEDO",
            Self::Normal => "NORMAL",
        }
    }
}

/// Interactive viewport transform gizmo mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TransformGizmoMode {
    #[default]
    Select,
    Translate,
    Rotate,
    Scale,
}

impl TransformGizmoMode {
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Select => Self::Translate,
            Self::Translate => Self::Rotate,
            Self::Rotate => Self::Scale,
            Self::Scale => Self::Select,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Select => "SELECT",
            Self::Translate => "TRANSLATE",
            Self::Rotate => "ROTATE",
            Self::Scale => "SCALE",
        }
    }
}

/// Active transform gizmo axis constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GizmoAxis {
    #[default]
    None,
    X,
    Y,
    Z,
    Free,
}

/// Smooth orbit / pan / zoom camera controller state (updates camera without rebuilding geometry/BLAS).
#[derive(Debug, Clone, PartialEq)]
pub struct OrbitCameraState {
    pub target: [f32; 3],
    pub target_goal: [f32; 3],
    pub yaw: f32,
    pub yaw_goal: f32,
    pub pitch: f32,
    pub pitch_goal: f32,
    pub distance: f32,
    pub distance_goal: f32,
    pub fov_y_rad: f32,
    pub aperture_radius: f32,
    pub focus_distance: f32,
    pub smoothing: f32,
}

impl Default for OrbitCameraState {
    fn default() -> Self {
        Self {
            target: [0.0, 0.9, 0.0],
            target_goal: [0.0, 0.9, 0.0],
            yaw: 0.38,
            yaw_goal: 0.38,
            pitch: 0.22,
            pitch_goal: 0.22,
            distance: 4.2,
            distance_goal: 4.2,
            fov_y_rad: 45.0_f32.to_radians(),
            aperture_radius: 0.0,
            focus_distance: 4.2,
            smoothing: 0.35,
        }
    }
}

impl OrbitCameraState {
    pub fn orbit_immediate(&mut self, dyaw: f32, dpitch: f32) {
        self.yaw += dyaw;
        self.pitch = (self.pitch + dpitch).clamp(-1.35, 1.35);
        self.yaw_goal = self.yaw;
        self.pitch_goal = self.pitch;
    }

    pub fn orbit_smooth(&mut self, dyaw: f32, dpitch: f32) {
        self.yaw_goal += dyaw;
        self.pitch_goal = (self.pitch_goal + dpitch).clamp(-1.35, 1.35);
    }

    pub fn pan_immediate(&mut self, dx_screen: f32, dy_screen: f32) {
        let (_, _, right, up) = self.basis();
        let pan_scale = self.distance * 0.0022;
        for i in 0..3 {
            let delta = -right[i] * dx_screen * pan_scale + up[i] * dy_screen * pan_scale;
            self.target[i] += delta;
            self.target_goal[i] = self.target[i];
        }
    }

    pub fn pan_smooth(&mut self, dx_screen: f32, dy_screen: f32) {
        let (_, _, right, up) = self.basis();
        let pan_scale = self.distance * 0.0022;
        for i in 0..3 {
            self.target_goal[i] += -right[i] * dx_screen * pan_scale + up[i] * dy_screen * pan_scale;
        }
    }

    pub fn zoom_immediate(&mut self, factor: f32) {
        if factor.is_finite() && factor > 0.0 {
            self.distance = (self.distance * factor).clamp(0.4, 80.0);
            self.distance_goal = self.distance;
            self.focus_distance = self.distance;
        }
    }

    pub fn zoom_smooth(&mut self, factor: f32) {
        if factor.is_finite() && factor > 0.0 {
            self.distance_goal = (self.distance_goal * factor).clamp(0.4, 80.0);
        }
    }

    /// Advances smooth damping toward goals; returns `true` if camera moved.
    pub fn step_smooth(&mut self, dt_sec: f32) -> bool {
        let alpha = (1.0 - (-dt_sec.max(0.0) / self.smoothing.max(1e-3)).exp()).clamp(0.0, 1.0);
        let mut changed = false;
        if (self.yaw_goal - self.yaw).abs() > 1e-5 {
            self.yaw += (self.yaw_goal - self.yaw) * alpha;
            changed = true;
        }
        if (self.pitch_goal - self.pitch).abs() > 1e-5 {
            self.pitch += (self.pitch_goal - self.pitch) * alpha;
            changed = true;
        }
        if (self.distance_goal - self.distance).abs() > 1e-5 {
            self.distance += (self.distance_goal - self.distance) * alpha;
            self.focus_distance = self.distance;
            changed = true;
        }
        for i in 0..3 {
            if (self.target_goal[i] - self.target[i]).abs() > 1e-5 {
                self.target[i] += (self.target_goal[i] - self.target[i]) * alpha;
                changed = true;
            }
        }
        changed
    }

    #[must_use]
    pub fn is_settling(&self) -> bool {
        (self.yaw_goal - self.yaw).abs() > 1e-4
            || (self.pitch_goal - self.pitch).abs() > 1e-4
            || (self.distance_goal - self.distance).abs() > 1e-4
            || (self.target_goal[0] - self.target[0]).abs() > 1e-4
            || (self.target_goal[1] - self.target[1]).abs() > 1e-4
            || (self.target_goal[2] - self.target[2]).abs() > 1e-4
    }

    /// Computes `(eye, forward, right, up)` camera basis vectors.
    #[must_use]
    pub fn basis(&self) -> ([f32; 3], [f32; 3], [f32; 3], [f32; 3]) {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.clamp(-1.35, 1.35).sin_cos();
        let eye = [
            self.target[0] + self.distance * cp * sy,
            self.target[1] + self.distance * sp,
            self.target[2] + self.distance * cp * cy,
        ];
        let forward = normalize3([
            self.target[0] - eye[0],
            self.target[1] - eye[1],
            self.target[2] - eye[2],
        ]);
        let world_up = if forward[1].abs() > 0.99 {
            [0.0, 0.0, 1.0]
        } else {
            [0.0, 1.0, 0.0]
        };
        let right = normalize3(cross3(forward, world_up));
        let up = normalize3(cross3(right, forward));
        (eye, forward, right, up)
    }
}

/// Editable local-to-world TRS transform for an interactive scene object.
#[derive(Debug, Clone, PartialEq)]
pub struct InteractiveObjectTransform {
    pub object_id: u64,
    pub name: String,
    pub material_id: u32,
    pub translation: [f32; 3],
    pub rotation_euler: [f32; 3],
    pub scale: [f32; 3],
}

impl InteractiveObjectTransform {
    #[must_use]
    pub fn new(object_id: u64, name: impl Into<String>, material_id: u32) -> Self {
        Self {
            object_id,
            name: name.into(),
            material_id,
            translation: [0.0, 0.0, 0.0],
            rotation_euler: [0.0, 0.0, 0.0],
            scale: [1.0, 1.0, 1.0],
        }
    }

    /// Computes a row-major `3x4` affine matrix `[r00, r01, r02, tx, r10..ty, r20..tz]`
    /// compatible with `gpu::ray_query::RayQueryInstance::transform`.
    #[must_use]
    pub fn to_row_major_3x4(&self) -> [f32; 12] {
        let (sx, cx) = self.rotation_euler[0].sin_cos();
        let (sy, cy) = self.rotation_euler[1].sin_cos();
        let (sz, cz) = self.rotation_euler[2].sin_cos();

        // Intrinsic Z * Y * X rotation * scale
        let r00 = cy * cz * self.scale[0];
        let r01 = (cz * sx * sy - cx * sz) * self.scale[1];
        let r02 = (cx * cz * sy + sx * sz) * self.scale[2];

        let r10 = cy * sz * self.scale[0];
        let r11 = (cx * cz + sx * sy * sz) * self.scale[1];
        let r12 = (-cz * sx + cx * sy * sz) * self.scale[2];

        let r20 = -sy * self.scale[0];
        let r21 = cy * sx * self.scale[1];
        let r22 = cx * cy * self.scale[2];

        [
            r00,
            r01,
            r02,
            self.translation[0],
            r10,
            r11,
            r12,
            self.translation[1],
            r20,
            r21,
            r22,
            self.translation[2],
        ]
    }
}

/// Editable material properties exposed in the studio inspector.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewportMaterialEdit {
    pub material_id: u32,
    pub name: String,
    pub base_color: [f32; 3],
    pub roughness: f32,
    pub metallic: f32,
    pub emission: [f32; 3],
    pub ior: f32,
}

impl Default for ViewportMaterialEdit {
    fn default() -> Self {
        Self {
            material_id: 0,
            name: "Default".to_string(),
            base_color: [0.75, 0.75, 0.75],
            roughness: 0.45,
            metallic: 0.0,
            emission: [0.0, 0.0, 0.0],
            ior: 1.5,
        }
    }
}

/// Scene lighting, exposure, and OCIO ACES 2.0 display parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewportLightingState {
    pub light_intensity: f32,
    pub exposure_ev: f32,
    pub hdri_intensity: f32,
    pub hdri_rotation_rad: f32,
    pub white_balance_k: f32,
    pub aces_ocio_enabled: bool,
}

impl Default for ViewportLightingState {
    fn default() -> Self {
        Self {
            light_intensity: 1.0,
            exposure_ev: 0.0,
            hdri_intensity: 1.0,
            hdri_rotation_rad: 0.0,
            white_balance_k: 6500.0,
            aces_ocio_enabled: true,
        }
    }
}

/// Progressive path-tracer convergence & performance telemetry.
#[derive(Debug, Clone, PartialEq)]
pub struct ProgressiveAccumState {
    pub accumulated_spp: u32,
    pub target_spp: u32,
    pub interactive_scale_div: u32,
    pub is_navigating: bool,
    pub converged: bool,
    pub active_rt_backend: String,
    pub last_render_width: u32,
    pub last_render_height: u32,
    pub last_pass_ms: f64,
    pub last_mrays_per_sec: f64,
    pub last_tlas_update_ms: f64,
    pub last_material_update_ms: f64,
    pub last_pick_ms: f64,
}

impl Default for ProgressiveAccumState {
    fn default() -> Self {
        Self {
            accumulated_spp: 0,
            target_spp: 16,
            interactive_scale_div: 2,
            is_navigating: false,
            converged: false,
            active_rt_backend: "Auto".to_string(),
            last_render_width: 0,
            last_render_height: 0,
            last_pass_ms: 0.0,
            last_mrays_per_sec: 0.0,
            last_tlas_update_ms: 0.0,
            last_material_update_ms: 0.0,
            last_pick_ms: 0.0,
        }
    }
}

/// Live `AssetWatcher` + `DerivedCache` + `AssetDb` telemetry for the editor inspector.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AssetWatcherInspectorState {
    pub enabled: bool,
    pub watched_root: String,
    pub tracked_files: usize,
    pub poll_count: u64,
    pub reload_count: u64,
    pub last_reloaded_uri: String,
    pub derived_cache_hits: u64,
    pub derived_cache_misses: u64,
    pub derived_dedup_saved_bytes: u64,
    pub db_persisted_assets: usize,
}

/// Summary status of a decoupled background compute job.
#[derive(Debug, Clone, PartialEq)]
pub struct BackgroundJobInfo {
    pub job_id: u64,
    pub label: String,
    pub progress: f32,
    pub completed: bool,
    pub succeeded: bool,
    pub summary: String,
}

/// Aggregated inspector & live viewport state owned by `editor-shell`.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewportInspectorState {
    pub quality_mode: ViewportQualityMode,
    pub aov_mode: ViewportAovMode,
    pub gizmo_mode: TransformGizmoMode,
    pub active_axis: GizmoAxis,
    pub selected_object_id: Option<u64>,
    pub selected_transform: Option<InteractiveObjectTransform>,
    pub selected_material: Option<ViewportMaterialEdit>,
    pub camera: OrbitCameraState,
    pub lighting: ViewportLightingState,
    pub accum: ProgressiveAccumState,
    pub watcher: AssetWatcherInspectorState,
    pub background_jobs: Vec<BackgroundJobInfo>,
    pub accum_dirty: bool,
    pub scene_tlas_dirty: bool,
    pub material_dirty: bool,
}

impl Default for ViewportInspectorState {
    fn default() -> Self {
        Self {
            quality_mode: ViewportQualityMode::Preview,
            aov_mode: ViewportAovMode::Beauty,
            gizmo_mode: TransformGizmoMode::Translate,
            active_axis: GizmoAxis::None,
            selected_object_id: None,
            selected_transform: None,
            selected_material: None,
            camera: OrbitCameraState::default(),
            lighting: ViewportLightingState::default(),
            accum: ProgressiveAccumState::default(),
            watcher: AssetWatcherInspectorState::default(),
            background_jobs: Vec::new(),
            accum_dirty: true,
            scene_tlas_dirty: false,
            material_dirty: false,
        }
    }
}

impl ViewportInspectorState {
    pub fn mark_camera_moved(&mut self) {
        self.accum_dirty = true;
        self.accum.accumulated_spp = 0;
        self.accum.converged = false;
        self.accum.is_navigating = true;
    }

    pub fn mark_scene_transform_changed(&mut self) {
        self.scene_tlas_dirty = true;
        self.accum_dirty = true;
        self.accum.accumulated_spp = 0;
        self.accum.converged = false;
    }

    pub fn mark_material_or_lighting_changed(&mut self) {
        self.material_dirty = true;
        self.accum_dirty = true;
        self.accum.accumulated_spp = 0;
        self.accum.converged = false;
    }

    pub fn reset_accumulation(&mut self) {
        self.accum_dirty = true;
        self.accum.accumulated_spp = 0;
        self.accum.converged = false;
    }

    /// Exports structured [`PropertyDescriptor`]s for the selected object & viewport settings.
    #[must_use]
    pub fn inspector_properties(&self) -> Vec<PropertyDescriptor> {
        let obj_id = self.selected_object_id.unwrap_or(0);
        let mut props = vec![
            PropertyDescriptor {
                object_id: obj_id,
                key: "viewport.quality_mode".to_string(),
                ty: PropertyType::Enum,
                value: CoreValue::Text(self.quality_mode.label().to_string()),
                editable: true,
            },
            PropertyDescriptor {
                object_id: obj_id,
                key: "viewport.aov_mode".to_string(),
                ty: PropertyType::Enum,
                value: CoreValue::Text(self.aov_mode.label().to_string()),
                editable: true,
            },
            PropertyDescriptor {
                object_id: obj_id,
                key: "viewport.gizmo_mode".to_string(),
                ty: PropertyType::Enum,
                value: CoreValue::Text(self.gizmo_mode.label().to_string()),
                editable: true,
            },
            PropertyDescriptor {
                object_id: obj_id,
                key: "lighting.intensity".to_string(),
                ty: PropertyType::Float,
                value: CoreValue::Float(f64::from(self.lighting.light_intensity)),
                editable: true,
            },
            PropertyDescriptor {
                object_id: obj_id,
                key: "lighting.exposure_ev".to_string(),
                ty: PropertyType::Float,
                value: CoreValue::Float(f64::from(self.lighting.exposure_ev)),
                editable: true,
            },
            PropertyDescriptor {
                object_id: obj_id,
                key: "lighting.aces_ocio".to_string(),
                ty: PropertyType::Bool,
                value: CoreValue::Bool(self.lighting.aces_ocio_enabled),
                editable: true,
            },
        ];

        if let Some(ref tr) = self.selected_transform {
            props.push(PropertyDescriptor {
                object_id: tr.object_id,
                key: "transform.tx".to_string(),
                ty: PropertyType::Float,
                value: CoreValue::Float(f64::from(tr.translation[0])),
                editable: true,
            });
            props.push(PropertyDescriptor {
                object_id: tr.object_id,
                key: "transform.ty".to_string(),
                ty: PropertyType::Float,
                value: CoreValue::Float(f64::from(tr.translation[1])),
                editable: true,
            });
            props.push(PropertyDescriptor {
                object_id: tr.object_id,
                key: "transform.tz".to_string(),
                ty: PropertyType::Float,
                value: CoreValue::Float(f64::from(tr.translation[2])),
                editable: true,
            });
        }

        if let Some(ref mat) = self.selected_material {
            props.push(PropertyDescriptor {
                object_id: obj_id,
                key: "material.roughness".to_string(),
                ty: PropertyType::Float,
                value: CoreValue::Float(f64::from(mat.roughness)),
                editable: true,
            });
            props.push(PropertyDescriptor {
                object_id: obj_id,
                key: "material.metallic".to_string(),
                ty: PropertyType::Float,
                value: CoreValue::Float(f64::from(mat.metallic)),
                editable: true,
            });
            props.push(PropertyDescriptor {
                object_id: obj_id,
                key: "material.albedo_r".to_string(),
                ty: PropertyType::Float,
                value: CoreValue::Float(f64::from(mat.base_color[0])),
                editable: true,
            });
        }

        props
    }
}

fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len > 1e-6 {
        [v[0] / len, v[1] / len, v[2] / len]
    } else {
        [0.0, 0.0, -1.0]
    }
}
