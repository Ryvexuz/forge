//! Versioned (`v1`) machine-discoverable AI-operable capability schema and registry.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use crate::AgentError;
use crate::json::{
    AgentJsonValueExt, JsonValue, obj_opt_str, obj_req, obj_req_str, obj_req_str_vec, parse_json, str_list_json,
    to_json_canonical, to_json_pretty,
};

/// Current capability schema version exposed by `core/agent-api`.
pub const CAPABILITY_SCHEMA_VERSION: &str = "v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CapabilityDomain {
    Scenes,
    Materials,
    Lighting,
    Rendering,
    Denoising,
    UpscalingEnhancement,
    VisualEvaluation,
    AssetDbQueries,
    Numerics,
    Geometry,
    Physics,
    Simulation,
    CodeIntelligence,
    NodeGraph,
}

impl CapabilityDomain {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Scenes => "scenes",
            Self::Materials => "materials",
            Self::Lighting => "lighting",
            Self::Rendering => "rendering",
            Self::Denoising => "denoising",
            Self::UpscalingEnhancement => "upscaling_enhancement",
            Self::VisualEvaluation => "visual_evaluation",
            Self::AssetDbQueries => "asset_db_queries",
            Self::Numerics => "numerics",
            Self::Geometry => "geometry",
            Self::Physics => "physics",
            Self::Simulation => "simulation",
            Self::CodeIntelligence => "code_intelligence",
            Self::NodeGraph => "nodegraph",
        }
    }

    pub const fn all() -> [Self; 14] {
        [
            Self::Scenes,
            Self::Materials,
            Self::Lighting,
            Self::Rendering,
            Self::Denoising,
            Self::UpscalingEnhancement,
            Self::VisualEvaluation,
            Self::AssetDbQueries,
            Self::Numerics,
            Self::Geometry,
            Self::Physics,
            Self::Simulation,
            Self::CodeIntelligence,
            Self::NodeGraph,
        ]
    }
}

impl FromStr for CapabilityDomain {
    type Err = AgentError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "scenes" => Ok(Self::Scenes),
            "materials" => Ok(Self::Materials),
            "lighting" => Ok(Self::Lighting),
            "rendering" => Ok(Self::Rendering),
            "denoising" => Ok(Self::Denoising),
            "upscaling_enhancement" | "enhancement" | "upscaling" => Ok(Self::UpscalingEnhancement),
            "visual_evaluation" | "visual_eval" => Ok(Self::VisualEvaluation),
            "asset_db_queries" | "asset_db" => Ok(Self::AssetDbQueries),
            "numerics" => Ok(Self::Numerics),
            "geometry" => Ok(Self::Geometry),
            "physics" => Ok(Self::Physics),
            "simulation" | "sim" => Ok(Self::Simulation),
            "code_intelligence" | "code_intel" => Ok(Self::CodeIntelligence),
            "nodegraph" | "node_graph" => Ok(Self::NodeGraph),
            other => Err(AgentError::ValidationFailed(format!(
                "unknown capability domain '{other}'"
            ))),
        }
    }
}

/// Honest maturity level of a wired backend provider (never overclaimed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BackendMaturity {
    Evaluated,
    Integrated,
    ProductionQualified,
}

impl BackendMaturity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Evaluated => "evaluated",
            Self::Integrated => "integrated",
            Self::ProductionQualified => "production_qualified",
        }
    }
}

impl fmt::Display for BackendMaturity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BackendMaturity {
    type Err = AgentError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "evaluated" => Ok(Self::Evaluated),
            "integrated" => Ok(Self::Integrated),
            "production_qualified" => Ok(Self::ProductionQualified),
            other => Err(AgentError::ValidationFailed(format!(
                "unknown backend maturity '{other}'"
            ))),
        }
    }
}

/// Machine-discoverable metadata for a concrete provider backend behind a capability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendDescriptor {
    pub id: String,
    pub provider: String,
    pub license: String,
    pub crate_path: String,
    pub maturity: BackendMaturity,
    pub summary: String,
    pub is_default: bool,
}

impl BackendDescriptor {
    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("id".into(), JsonValue::String(self.id.clone()));
        map.insert("provider".into(), JsonValue::String(self.provider.clone()));
        map.insert("license".into(), JsonValue::String(self.license.clone()));
        map.insert(
            "crate_path".into(),
            JsonValue::String(self.crate_path.clone()),
        );
        map.insert(
            "maturity".into(),
            JsonValue::String(self.maturity.as_str().to_string()),
        );
        map.insert("summary".into(), JsonValue::String(self.summary.clone()));
        map.insert("is_default".into(), JsonValue::Bool(self.is_default));
        JsonValue::Object(map)
    }

    pub fn from_json_value(val: &JsonValue) -> Result<Self, AgentError> {
        let map = val.req_object()?;
        Ok(Self {
            id: obj_req_str(map, "id")?.to_string(),
            provider: obj_req_str(map, "provider")?.to_string(),
            license: obj_req_str(map, "license")?.to_string(),
            crate_path: obj_req_str(map, "crate_path")?.to_string(),
            maturity: obj_req_str(map, "maturity")?.parse()?,
            summary: obj_req_str(map, "summary")?.to_string(),
            is_default: obj_req(map, "is_default")?.req_bool()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PermissionScope {
    ReadOnly,
    SceneMutate,
    Compute,
    Destructive,
}

impl PermissionScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::SceneMutate => "scene_mutate",
            Self::Compute => "compute",
            Self::Destructive => "destructive",
        }
    }
}

impl FromStr for PermissionScope {
    type Err = AgentError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "read_only" => Ok(Self::ReadOnly),
            "scene_mutate" => Ok(Self::SceneMutate),
            "compute" => Ok(Self::Compute),
            "destructive" => Ok(Self::Destructive),
            other => Err(AgentError::ValidationFailed(format!(
                "unknown permission scope '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParameterSpec {
    pub name: String,
    pub param_type: String,
    pub required: bool,
    pub description: String,
    pub allowed_values: Vec<String>,
    pub min_value: Option<f64>,
    pub max_value: Option<f64>,
}

impl ParameterSpec {
    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("name".into(), JsonValue::String(self.name.clone()));
        map.insert("param_type".into(), JsonValue::String(self.param_type.clone()));
        map.insert("required".into(), JsonValue::Bool(self.required));
        map.insert(
            "description".into(),
            JsonValue::String(self.description.clone()),
        );
        map.insert(
            "allowed_values".into(),
            str_list_json(&self.allowed_values),
        );
        map.insert(
            "min_value".into(),
            self.min_value.map_or(JsonValue::Null, JsonValue::Float),
        );
        map.insert(
            "max_value".into(),
            self.max_value.map_or(JsonValue::Null, JsonValue::Float),
        );
        JsonValue::Object(map)
    }

    pub fn from_json_value(val: &JsonValue) -> Result<Self, AgentError> {
        let map = val.req_object()?;
        let min_value = match map.get("min_value") {
            None | Some(JsonValue::Null) => None,
            Some(v) => Some(v.req_f64()?),
        };
        let max_value = match map.get("max_value") {
            None | Some(JsonValue::Null) => None,
            Some(v) => Some(v.req_f64()?),
        };
        Ok(Self {
            name: obj_req_str(map, "name")?.to_string(),
            param_type: obj_req_str(map, "param_type")?.to_string(),
            required: obj_req(map, "required")?.req_bool()?,
            description: obj_req_str(map, "description")?.to_string(),
            allowed_values: obj_req_str_vec(map, "allowed_values")?,
            min_value,
            max_value,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityBudget {
    pub max_resolution: [u32; 2],
    pub max_samples_per_pixel: u32,
    pub max_memory_mb: u32,
    pub max_timeout_ms: u64,
    pub max_batch_items: usize,
}

impl CapabilityBudget {
    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "max_resolution".into(),
            JsonValue::Array(vec![
                JsonValue::Int(i64::from(self.max_resolution[0])),
                JsonValue::Int(i64::from(self.max_resolution[1])),
            ]),
        );
        map.insert(
            "max_samples_per_pixel".into(),
            JsonValue::Int(i64::from(self.max_samples_per_pixel)),
        );
        map.insert(
            "max_memory_mb".into(),
            JsonValue::Int(i64::from(self.max_memory_mb)),
        );
        map.insert(
            "max_timeout_ms".into(),
            JsonValue::Int(self.max_timeout_ms as i64),
        );
        map.insert(
            "max_batch_items".into(),
            JsonValue::Int(self.max_batch_items as i64),
        );
        JsonValue::Object(map)
    }

    pub fn from_json_value(val: &JsonValue) -> Result<Self, AgentError> {
        let map = val.req_object()?;
        let res = obj_req(map, "max_resolution")?.req_array()?;
        if res.len() != 2 {
            return Err(AgentError::SerializationError(
                "max_resolution must have 2 elements".to_string(),
            ));
        }
        Ok(Self {
            max_resolution: [res[0].req_u32()?, res[1].req_u32()?],
            max_samples_per_pixel: obj_req(map, "max_samples_per_pixel")?.req_u32()?,
            max_memory_mb: obj_req(map, "max_memory_mb")?.req_u32()?,
            max_timeout_ms: obj_req(map, "max_timeout_ms")?.req_u64()?,
            max_batch_items: obj_req(map, "max_batch_items")?.req_usize()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionBoundary {
    pub scope: PermissionScope,
    pub requires_explicit_approval: bool,
    pub allow_generative_hallucination: bool,
    pub allowed_modes: Vec<String>,
    pub denied_operations: Vec<String>,
}

impl PermissionBoundary {
    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "scope".into(),
            JsonValue::String(self.scope.as_str().to_string()),
        );
        map.insert(
            "requires_explicit_approval".into(),
            JsonValue::Bool(self.requires_explicit_approval),
        );
        map.insert(
            "allow_generative_hallucination".into(),
            JsonValue::Bool(self.allow_generative_hallucination),
        );
        map.insert("allowed_modes".into(), str_list_json(&self.allowed_modes));
        map.insert(
            "denied_operations".into(),
            str_list_json(&self.denied_operations),
        );
        JsonValue::Object(map)
    }

    pub fn from_json_value(val: &JsonValue) -> Result<Self, AgentError> {
        let map = val.req_object()?;
        Ok(Self {
            scope: obj_req_str(map, "scope")?.parse()?,
            requires_explicit_approval: obj_req(map, "requires_explicit_approval")?.req_bool()?,
            allow_generative_hallucination: obj_req(map, "allow_generative_hallucination")?
                .req_bool()?,
            allowed_modes: obj_req_str_vec(map, "allowed_modes")?,
            denied_operations: obj_req_str_vec(map, "denied_operations")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CapabilityDescriptor {
    pub id: String,
    pub domain: CapabilityDomain,
    pub summary: String,
    pub supported_formats: Vec<String>,
    pub supported_features: Vec<String>,
    pub parameters: Vec<ParameterSpec>,
    pub backends: Vec<BackendDescriptor>,
    pub resource_budget: CapabilityBudget,
    pub permission: PermissionBoundary,
}

impl CapabilityDescriptor {
    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("id".into(), JsonValue::String(self.id.clone()));
        map.insert(
            "domain".into(),
            JsonValue::String(self.domain.as_str().to_string()),
        );
        map.insert("summary".into(), JsonValue::String(self.summary.clone()));
        map.insert(
            "supported_formats".into(),
            str_list_json(&self.supported_formats),
        );
        map.insert(
            "supported_features".into(),
            str_list_json(&self.supported_features),
        );
        map.insert(
            "parameters".into(),
            JsonValue::Array(self.parameters.iter().map(ParameterSpec::to_json_value).collect()),
        );
        map.insert(
            "backends".into(),
            JsonValue::Array(self.backends.iter().map(BackendDescriptor::to_json_value).collect()),
        );
        map.insert("resource_budget".into(), self.resource_budget.to_json_value());
        map.insert("permission".into(), self.permission.to_json_value());
        JsonValue::Object(map)
    }

    pub fn from_json_value(val: &JsonValue) -> Result<Self, AgentError> {
        let map = val.req_object()?;
        let param_arr = obj_req(map, "parameters")?.req_array()?;
        let mut parameters = Vec::with_capacity(param_arr.len());
        for p in param_arr {
            parameters.push(ParameterSpec::from_json_value(p)?);
        }
        let mut backends = Vec::new();
        if let Some(b_val) = map.get("backends") {
            for b in b_val.req_array()? {
                backends.push(BackendDescriptor::from_json_value(b)?);
            }
        }
        Ok(Self {
            id: obj_req_str(map, "id")?.to_string(),
            domain: obj_req_str(map, "domain")?.parse()?,
            summary: obj_req_str(map, "summary")?.to_string(),
            supported_formats: obj_req_str_vec(map, "supported_formats")?,
            supported_features: obj_req_str_vec(map, "supported_features")?,
            parameters,
            backends,
            resource_budget: CapabilityBudget::from_json_value(obj_req(map, "resource_budget")?)?,
            permission: PermissionBoundary::from_json_value(obj_req(map, "permission")?)?,
        })
    }
}

/// Versioned (`v1`) machine-discoverable registry of Broadsword headless AI capabilities.
#[derive(Debug, Clone, PartialEq)]
pub struct CapabilityRegistry {
    pub schema_version: String,
    pub registry_id: String,
    pub capabilities: BTreeMap<String, CapabilityDescriptor>,
}

impl Default for CapabilityRegistry {
    fn default() -> Self {
        Self::v1_default()
    }
}

impl CapabilityRegistry {
    /// Construct the canonical `v1` capability registry across all 14 studio & engine domains.
    pub fn v1_default() -> Self {
        let mut reg = Self {
            schema_version: CAPABILITY_SCHEMA_VERSION.to_string(),
            registry_id: "broadsword.agent_api.v1".to_string(),
            capabilities: BTreeMap::new(),
        };

        reg.register(CapabilityDescriptor {
            id: "scenes.configure".into(),
            domain: CapabilityDomain::Scenes,
            summary: "Configure scene entities, transforms, roles, and visibility headlessly.".into(),
            supported_formats: vec_str(&["bsscene", "usda", "usdc", "glb", "gltf"]),
            supported_features: vec_str(&[
                "entity_upsert",
                "transform_edit",
                "hierarchy_query",
                "deterministic_replay",
            ]),
            parameters: vec![
                param("entity_id", "string", true, "Unique scene entity identifier", &[], None, None),
                param("position", "vec3", true, "World-space XYZ translation in meters", &[], None, None),
                param("scale", "vec3", true, "Positive finite XYZ scale", &[], Some(0.001), Some(10_000.0)),
                param("rotation_deg", "vec3", false, "Euler XYZ rotation in degrees", &[], None, None),
            ],
            backends: vec![backend(
                "live_document",
                "Broadsword LiveDocument",
                "FirstParty",
                "core/live-link",
                BackendMaturity::Integrated,
                "Canonical SpatialFrame scene entity & AssetDb metadata store",
                true,
            )],
            resource_budget: CapabilityBudget {
                max_resolution: [0, 0],
                max_samples_per_pixel: 0,
                max_memory_mb: 512,
                max_timeout_ms: 5_000,
                max_batch_items: 256,
            },
            permission: PermissionBoundary {
                scope: PermissionScope::SceneMutate,
                requires_explicit_approval: false,
                allow_generative_hallucination: false,
                allowed_modes: vec_str(&["headless", "deterministic"]),
                denied_operations: vec_str(&["delete_workspace", "modify_host_fs"]),
            },
        });

        reg.register(CapabilityDescriptor {
            id: "materials.configure".into(),
            domain: CapabilityDomain::Materials,
            summary: "Configure PBR material properties and bind albedo/normal/roughness textures.".into(),
            supported_formats: vec_str(&["bsmat", "mtlx", "mat"]),
            supported_features: vec_str(&[
                "pbr_metallic_roughness",
                "texture_binding",
                "asset_dependency_link",
            ]),
            parameters: vec![
                param("entity_id", "string", true, "Target entity identifier", &[], None, None),
                param("material_name", "string", true, "Material preset or asset name", &[], None, None),
                param("base_color", "vec4", true, "Linear RGBA base color [0..1]", &[], Some(0.0), Some(1.0)),
                param("roughness", "number", true, "Microfacet roughness [0..1]", &[], Some(0.0), Some(1.0)),
                param("metallic", "number", true, "Metallic factor [0..1]", &[], Some(0.0), Some(1.0)),
            ],
            backends: vec![backend(
                "live_document_pbr",
                "Broadsword MaterialSpec",
                "FirstParty",
                "core/live-link",
                BackendMaturity::Integrated,
                "Metallic-roughness PBR material parameter store",
                true,
            )],
            resource_budget: CapabilityBudget {
                max_resolution: [0, 0],
                max_samples_per_pixel: 0,
                max_memory_mb: 256,
                max_timeout_ms: 5_000,
                max_batch_items: 256,
            },
            permission: PermissionBoundary {
                scope: PermissionScope::SceneMutate,
                requires_explicit_approval: false,
                allow_generative_hallucination: false,
                allowed_modes: vec_str(&["headless", "pbr_validated"]),
                denied_operations: vec_str(&["arbitrary_shader_eval"]),
            },
        });

        reg.register(CapabilityDescriptor {
            id: "lighting.configure".into(),
            domain: CapabilityDomain::Lighting,
            summary: "Configure directional, point, area, and HDRI environment lighting rigs.".into(),
            supported_formats: vec_str(&["exr", "hdr", "bslight"]),
            supported_features: vec_str(&[
                "directional",
                "point",
                "area",
                "hdri_environment",
                "exposure_control",
            ]),
            parameters: vec![
                param("light_id", "string", true, "Light identifier", &[], None, None),
                param(
                    "light_type",
                    "string",
                    true,
                    "Light emitter kind",
                    &["directional", "point", "area", "hdri_environment"],
                    None,
                    None,
                ),
                param("intensity", "number", true, "Radiant intensity >= 0", &[], Some(0.0), Some(1_000_000.0)),
            ],
            backends: vec![backend(
                "live_document_lighting",
                "Broadsword ConfiguredLight",
                "FirstParty",
                "core/agent-api",
                BackendMaturity::Integrated,
                "Physical directional/area/HDRI lighting rig state",
                true,
            )],
            resource_budget: CapabilityBudget {
                max_resolution: [8192, 4096],
                max_samples_per_pixel: 0,
                max_memory_mb: 512,
                max_timeout_ms: 5_000,
                max_batch_items: 64,
            },
            permission: PermissionBoundary {
                scope: PermissionScope::SceneMutate,
                requires_explicit_approval: false,
                allow_generative_hallucination: false,
                allowed_modes: vec_str(&["headless", "physically_based"]),
                denied_operations: vec![],
            },
        });

        reg.register(CapabilityDescriptor {
            id: "rendering.invoke_headless".into(),
            domain: CapabilityDomain::Rendering,
            summary: "Invoke deterministic headless rendering with beauty and auxiliary AOV outputs via Embree4 or StudioBvh.".into(),
            supported_formats: vec_str(&["exr", "png", "raw_rgba32f"]),
            supported_features: vec_str(&[
                "headless_render",
                "aov_export",
                "locked_seed",
                "deterministic_frame",
                "embree4_cpu_rt",
                "studio_bvh_fallback",
            ]),
            parameters: vec![
                param("output_uri", "string", true, "Destination AssetDb URI", &[], None, None),
                param("width", "integer", true, "Image width in pixels", &[], Some(1.0), Some(8192.0)),
                param("height", "integer", true, "Image height in pixels", &[], Some(1.0), Some(8192.0)),
                param("samples_per_pixel", "integer", true, "Path-tracer SPP", &[], Some(1.0), Some(4096.0)),
                param("seed", "integer", true, "Deterministic RNG seed", &[], Some(0.0), None),
            ],
            backends: vec![
                backend(
                    "embree4",
                    "Intel Embree v4.5.0",
                    "Apache-2.0",
                    "domains/render/path-tracer::embree_rt::Embree4Accel",
                    BackendMaturity::Integrated,
                    "Dynamic C-ABI Intel Embree 4.5.0 BVH/TLAS CPU ray-tracing backend",
                    true,
                ),
                backend(
                    "studio_bvh",
                    "Broadsword StudioBvh",
                    "FirstParty",
                    "domains/render/path-tracer::embree_rt::StudioBvhAccel",
                    BackendMaturity::Integrated,
                    "Pure-Rust binned-SAH f32 CPU ray-tracing backend & automatic fallback",
                    false,
                ),
                backend(
                    "bvh_reference",
                    "Broadsword Bvh Reference",
                    "FirstParty",
                    "domains/render/path-tracer::integrator::render_candidate",
                    BackendMaturity::Integrated,
                    "f64 reference path-tracer integrator over path_tracer::bvh::Bvh",
                    false,
                ),
            ],
            resource_budget: CapabilityBudget {
                max_resolution: [8192, 8192],
                max_samples_per_pixel: 4096,
                max_memory_mb: 2048,
                max_timeout_ms: 120_000,
                max_batch_items: 16,
            },
            permission: PermissionBoundary {
                scope: PermissionScope::Compute,
                requires_explicit_approval: false,
                allow_generative_hallucination: false,
                allowed_modes: vec_str(&["deterministic", "headless"]),
                denied_operations: vec_str(&["gui_window_spawn"]),
            },
        });

        reg.register(CapabilityDescriptor {
            id: "denoising.denoise_aovs".into(),
            domain: CapabilityDomain::Denoising,
            summary: "Denoise HDR beauty buffers using feature-guided joint a-trous, temporal variance, or OIDN AOVs.".into(),
            supported_formats: vec_str(&["raw_rgba32f", "exr", "png"]),
            supported_features: vec_str(&[
                "joint_atrous",
                "temporal_variance_guided",
                "albedo_normal_guided",
                "oidn_dynlib_ready",
            ]),
            parameters: vec![
                param("aovs", "string[]", false, "Auxiliary AOV guides (albedo, normal, variance)", &["albedo", "normal", "variance"], None, None),
            ],
            backends: vec![
                backend(
                    "joint_atrous",
                    "JointATrousDenoiser",
                    "FirstParty",
                    "platform/mediaio::denoise",
                    BackendMaturity::Integrated,
                    "Albedo/normal/variance-guided edge-aware joint a-trous HDR denoiser",
                    true,
                ),
                backend(
                    "oidn_dynlib",
                    "Intel OIDN v2.5.1",
                    "Apache-2.0",
                    "platform/mediaio::denoise::OidnDenoiser",
                    BackendMaturity::Evaluated,
                    "Optional dynamic C-ABI OpenImageDenoise backend",
                    false,
                ),
            ],
            resource_budget: CapabilityBudget {
                max_resolution: [8192, 8192],
                max_samples_per_pixel: 0,
                max_memory_mb: 1024,
                max_timeout_ms: 60_000,
                max_batch_items: 32,
            },
            permission: PermissionBoundary {
                scope: PermissionScope::Compute,
                requires_explicit_approval: false,
                allow_generative_hallucination: false,
                allowed_modes: vec_str(&["faithful_reconstruction"]),
                denied_operations: vec_str(&["unbounded_hallucination"]),
            },
        });

        reg.register(CapabilityDescriptor {
            id: "enhancement.upscale_or_enhance".into(),
            domain: CapabilityDomain::UpscalingEnhancement,
            summary: "Upscale/enhance images with explicit FidelityMode gating prohibiting silent hallucination.".into(),
            supported_formats: vec_str(&["png", "exr", "raw_rgba8", "raw_rgba32f"]),
            supported_features: vec_str(&[
                "lanczos3",
                "mitchell_netravali",
                "edge_directed",
                "tiled_out_of_core_32k",
                "neural_backend_gated",
            ]),
            parameters: vec![
                param("scale_factor", "integer", true, "Upscale multiplier", &[], Some(1.0), Some(8.0)),
                param(
                    "fidelity_mode",
                    "string",
                    true,
                    "Explicit fidelity boundary",
                    &["faithful_reconstruction", "generative_enhancement"],
                    None,
                    None,
                ),
                param(
                    "algorithm",
                    "string",
                    true,
                    "Resampling or enhancement backend",
                    &["lanczos3", "mitchell_netravali", "edge_directed", "neural_gated"],
                    None,
                    None,
                ),
            ],
            backends: vec![
                backend(
                    "lanczos3",
                    "MediaIO Lanczos3",
                    "FirstParty",
                    "platform/mediaio::upscale",
                    BackendMaturity::Integrated,
                    "Separable 6-tap Lanczos3 faithful resampling",
                    true,
                ),
                backend(
                    "mitchell_netravali",
                    "MediaIO Mitchell-Netravali",
                    "FirstParty",
                    "platform/mediaio::upscale",
                    BackendMaturity::Integrated,
                    "Separable 4-tap cubic resampling",
                    false,
                ),
                backend(
                    "edge_directed",
                    "MediaIO Edge-Directed",
                    "FirstParty",
                    "platform/mediaio::upscale",
                    BackendMaturity::Integrated,
                    "Structure-tensor anisotropic resampling",
                    false,
                ),
                backend(
                    "neural_gated",
                    "Policy-Gated Generative Upscaler",
                    "FirstParty",
                    "platform/mediaio::upscale",
                    BackendMaturity::Evaluated,
                    "Explicitly gated generative enhancement slot (disabled by default)",
                    false,
                ),
            ],
            resource_budget: CapabilityBudget {
                max_resolution: [32768, 18432],
                max_samples_per_pixel: 0,
                max_memory_mb: 256,
                max_timeout_ms: 300_000,
                max_batch_items: 8,
            },
            permission: PermissionBoundary {
                scope: PermissionScope::Compute,
                requires_explicit_approval: true,
                allow_generative_hallucination: false,
                allowed_modes: vec_str(&["faithful_reconstruction"]),
                denied_operations: vec_str(&["silent_generative_hallucination"]),
            },
        });

        reg.register(CapabilityDescriptor {
            id: "visual_eval.compare".into(),
            domain: CapabilityDomain::VisualEvaluation,
            summary: "Run controlled image/render comparisons with locked seed, ROI crop, and structured perceptual metrics.".into(),
            supported_formats: vec_str(&["png", "exr", "json"]),
            supported_features: vec_str(&[
                "rmse",
                "psnr_db",
                "ssim",
                "ciede2000",
                "edge_similarity",
                "silhouette_iou",
                "comparison_sheet",
            ]),
            parameters: vec![
                param("reference_uri", "string", true, "Ground-truth reference asset URI", &[], None, None),
                param("candidate_uris", "string[]", true, "Candidate asset URIs to compare", &[], None, None),
                param("locked_seed", "integer", true, "Locked seed enforcing controlled comparison", &[], Some(0.0), None),
            ],
            backends: vec![backend(
                "mediaio_visual_eval",
                "MediaIO VisualEval",
                "FirstParty",
                "platform/mediaio::visual_eval",
                BackendMaturity::Integrated,
                "RMSE/PSNR/SSIM/CIEDE2000/gradient/IoU quantitative image comparison",
                true,
            )],
            resource_budget: CapabilityBudget {
                max_resolution: [32768, 18432],
                max_samples_per_pixel: 0,
                max_memory_mb: 512,
                max_timeout_ms: 60_000,
                max_batch_items: 32,
            },
            permission: PermissionBoundary {
                scope: PermissionScope::ReadOnly,
                requires_explicit_approval: false,
                allow_generative_hallucination: false,
                allowed_modes: vec_str(&["read_only", "deterministic"]),
                denied_operations: vec![],
            },
        });

        reg.register(CapabilityDescriptor {
            id: "asset_db.query".into(),
            domain: CapabilityDomain::AssetDbQueries,
            summary: "Inspect assets, SHA-256 content hashes, dependency DAG edges, transitive invalidations, and rkyv/lz4 snapshots.".into(),
            supported_formats: vec_str(&["bsdb-v1", "bsdc-v1", "bsdc-rkyv-lz4", "json"]),
            supported_features: vec_str(&[
                "uri_prefix_scan",
                "kind_filter",
                "transitive_dependents",
                "sha256_integrity",
                "rkyv_lz4_snapshot",
            ]),
            parameters: vec![
                param("uri_prefix", "string", false, "Optional URI prefix filter", &[], None, None),
                param("kind", "string", false, "Optional AssetKind filter", &[], None, None),
                param("include_dependents_of", "string", false, "Optional root URI for transitive dependents", &[], None, None),
            ],
            backends: vec![
                backend(
                    "rkyv_lz4",
                    "rkyv 0.8 + lz4_flex",
                    "MIT",
                    "core/asset-db::codec",
                    BackendMaturity::Integrated,
                    "Bytecheck-validated zero-copy rkyv + decompression-guarded LZ4 snapshot codec",
                    true,
                ),
                backend(
                    "bsdb_v1",
                    "AssetDb / DerivedCache",
                    "FirstParty",
                    "core/asset-db",
                    BackendMaturity::Integrated,
                    "Content-addressed AssetDb and PackedCsrGraph dependency DAG store",
                    false,
                ),
            ],
            resource_budget: CapabilityBudget {
                max_resolution: [0, 0],
                max_samples_per_pixel: 0,
                max_memory_mb: 128,
                max_timeout_ms: 5_000,
                max_batch_items: 1024,
            },
            permission: PermissionBoundary {
                scope: PermissionScope::ReadOnly,
                requires_explicit_approval: false,
                allow_generative_hallucination: false,
                allowed_modes: vec_str(&["read_only"]),
                denied_operations: vec_str(&["raw_blob_delete"]),
            },
        });

        reg.register(CapabilityDescriptor {
            id: "numerics.compute".into(),
            domain: CapabilityDomain::Numerics,
            summary: "Run faer dense/sparse linear algebra, rustfft spectral transforms, and NeDO geometric optimization/fairing.".into(),
            supported_formats: vec_str(&["f64", "f32", "csr", "json"]),
            supported_features: vec_str(&[
                "dense_lu_cholesky_svd_eigen",
                "sparse_cholesky_lu",
                "arbitrary_length_fft",
                "nedo_mesh_fairing",
            ]),
            parameters: vec![
                param("action", "string", true, "Numerics kernel action", &["solve_linear", "fft_roundtrip", "mesh_fairing"], None, None),
                param("size", "integer", false, "Problem dimension or FFT length", &[], Some(2.0), Some(65536.0)),
            ],
            backends: vec![
                backend(
                    "faer",
                    "faer 0.24",
                    "MIT",
                    "core/numerics::{dense,sparse}",
                    BackendMaturity::Integrated,
                    "SIMD dense LU/Cholesky/QR/SVD/SymEigen and sparse Cholesky/LU solvers",
                    true,
                ),
                backend(
                    "rustfft",
                    "rustfft 6.4",
                    "MIT OR Apache-2.0",
                    "core/numerics::fft",
                    BackendMaturity::Integrated,
                    "Arbitrary-length complex forward/inverse FFT plans (f64 and f32)",
                    false,
                ),
                backend(
                    "nedo_fairing",
                    "NeDO 2026-12-05",
                    "Apache-2.0",
                    "core/numerics::nedo",
                    BackendMaturity::Integrated,
                    "Neural Deformable Optimizer CPU solver & irregular surface fairing pilot",
                    false,
                ),
            ],
            resource_budget: CapabilityBudget {
                max_resolution: [0, 0],
                max_samples_per_pixel: 0,
                max_memory_mb: 512,
                max_timeout_ms: 30_000,
                max_batch_items: 256,
            },
            permission: PermissionBoundary {
                scope: PermissionScope::Compute,
                requires_explicit_approval: false,
                allow_generative_hallucination: false,
                allowed_modes: vec_str(&["deterministic", "headless"]),
                denied_operations: vec![],
            },
        });

        reg.register(CapabilityDescriptor {
            id: "geometry.mesh_ops".into(),
            domain: CapabilityDomain::Geometry,
            summary: "Execute parry3d BVH spatial queries, robust Shewchuk exact predicates, and meshopt optimization/QEM/meshlets.".into(),
            supported_formats: vec_str(&["trimesh", "meshlet", "json"]),
            supported_features: vec_str(&[
                "bvh_point_projection",
                "bvh_raycast",
                "gjk_epa_contact",
                "exact_orient_predicates",
                "acmr_overdraw_opt",
                "qem_simplification",
                "meshlet_building",
            ]),
            parameters: vec![
                param("action", "string", true, "Geometry operation", &["spatial_query", "exact_predicates", "optimize_simplify_meshlets"], None, None),
            ],
            backends: vec![
                backend(
                    "parry3d",
                    "parry3d 0.31.1",
                    "Apache-2.0",
                    "core/mesh-kernel::spatial",
                    BackendMaturity::Integrated,
                    "4-wide SIMD BVH TriMesh point projection, raycast, AABB, and GJK/EPA contact queries",
                    true,
                ),
                backend(
                    "robust",
                    "robust 1.2.0",
                    "MIT OR Apache-2.0",
                    "core/mesh-kernel::predicates",
                    BackendMaturity::Integrated,
                    "Adaptive Shewchuk exact orient2d/orient3d/incircle/insphere geometric predicates",
                    false,
                ),
                backend(
                    "meshopt",
                    "meshopt 0.7.0",
                    "MIT OR Apache-2.0",
                    "core/adaptive-geom::optimize",
                    BackendMaturity::Integrated,
                    "Vertex cache/overdraw/fetch optimization, QEM simplification, and meshlet packing",
                    false,
                ),
            ],
            resource_budget: CapabilityBudget {
                max_resolution: [0, 0],
                max_samples_per_pixel: 0,
                max_memory_mb: 512,
                max_timeout_ms: 30_000,
                max_batch_items: 256,
            },
            permission: PermissionBoundary {
                scope: PermissionScope::Compute,
                requires_explicit_approval: false,
                allow_generative_hallucination: false,
                allowed_modes: vec_str(&["deterministic", "headless"]),
                denied_operations: vec![],
            },
        });

        reg.register(CapabilityDescriptor {
            id: "physics.rigid_body".into(),
            domain: CapabilityDomain::Physics,
            summary: "Step rigid-body dynamics, joints, and TriMesh/convex collisions via Rapier3d or BuiltinPgs.".into(),
            supported_formats: vec_str(&["bsbody", "trimesh", "json"]),
            supported_features: vec_str(&[
                "rigid_step",
                "trimesh_collision",
                "continuous_collision_detection",
                "deterministic_replay",
            ]),
            parameters: vec![
                param("steps", "integer", false, "Simulation step count", &[], Some(1.0), Some(20_000.0)),
                param("dt_s", "number", false, "Fixed timestep in seconds", &[], Some(1e-6), Some(0.1)),
            ],
            backends: vec![
                backend(
                    "builtin_pgs",
                    "Broadsword BuiltinPgs",
                    "FirstParty",
                    "domains/physics/rigid-body::step",
                    BackendMaturity::Integrated,
                    "Deterministic f64 SAP broadphase + GJK/EPA + sequential-impulse PGS solver",
                    true,
                ),
                backend(
                    "rapier3d",
                    "rapier3d 0.36.1",
                    "Apache-2.0",
                    "domains/physics/rigid-body::rapier_backend",
                    BackendMaturity::Integrated,
                    "BVH broadphase + Parry narrowphase + impulse PGS/CCD rigid-body solver with TriMesh support",
                    false,
                ),
            ],
            resource_budget: CapabilityBudget {
                max_resolution: [0, 0],
                max_samples_per_pixel: 0,
                max_memory_mb: 1024,
                max_timeout_ms: 60_000,
                max_batch_items: 64,
            },
            permission: PermissionBoundary {
                scope: PermissionScope::Compute,
                requires_explicit_approval: false,
                allow_generative_hallucination: false,
                allowed_modes: vec_str(&["deterministic", "headless"]),
                denied_operations: vec![],
            },
        });

        reg.register(CapabilityDescriptor {
            id: "physics.soft_body".into(),
            domain: CapabilityDomain::Physics,
            summary: "Simulate cloth, dihedral hinges, and hyperelastic soft-body volumes via Pure XPBD or opt-in NeDO.".into(),
            supported_formats: vec_str(&["bschar", "cloth", "tet", "json"]),
            supported_features: vec_str(&[
                "pure_xpbd_default",
                "nedo_cpu_solver",
                "nedo_gpu_solver",
                "stable_neohookean",
            ]),
            parameters: vec![
                param("mode", "string", false, "Execution mode (cpu or gpu)", &["cpu", "gpu"], None, None),
            ],
            backends: vec![
                backend(
                    "pure_xpbd",
                    "Broadsword Pure XPBD",
                    "FirstParty",
                    "domains/physics/soft-body::solver",
                    BackendMaturity::Integrated,
                    "Preserved default XPBD cloth/hair/tissue solver (SoftBodyConfig::pure_xpbd_profile)",
                    true,
                ),
                backend(
                    "nedo_soft_body",
                    "NeDO Soft-Body Solver",
                    "Apache-2.0",
                    "domains/physics/soft-body::nedo_backend",
                    BackendMaturity::Integrated,
                    "Opt-in CPU/GPU neural-deformable coupled cloth/hinge/tet elasticity solver",
                    false,
                ),
            ],
            resource_budget: CapabilityBudget {
                max_resolution: [0, 0],
                max_samples_per_pixel: 0,
                max_memory_mb: 1024,
                max_timeout_ms: 60_000,
                max_batch_items: 16,
            },
            permission: PermissionBoundary {
                scope: PermissionScope::Compute,
                requires_explicit_approval: false,
                allow_generative_hallucination: false,
                allowed_modes: vec_str(&["deterministic", "headless"]),
                denied_operations: vec![],
            },
        });

        reg.register(CapabilityDescriptor {
            id: "simulation.fem".into(),
            domain: CapabilityDomain::Simulation,
            summary: "Solve 3D linear statics via DirectFactor sparse Cholesky or finite-strain nonlinear hyperelasticity via NeDO.".into(),
            supported_formats: vec_str(&["tetmesh", "fem_json"]),
            supported_features: vec_str(&[
                "linear_elasticity_direct_factor",
                "reusable_cholesky_factor",
                "nonlinear_stable_neohookean",
                "nonlinear_stv_kirchhoff",
            ]),
            parameters: vec![
                param("model", "string", false, "Constitutive model", &["linear", "stable_neohookean", "st_venant_kirchhoff"], None, None),
            ],
            backends: vec![
                backend(
                    "fem_direct_factor",
                    "fem::DirectFactor (faer)",
                    "MIT",
                    "domains/sim/fem::solver::DirectFactor",
                    BackendMaturity::Integrated,
                    "Reusable sparse LL^T Cholesky factorization for linear elasticity & thermal FEM",
                    true,
                ),
                backend(
                    "fem_nonlinear_nedo",
                    "fem::nonlinear (NeDO)",
                    "Apache-2.0",
                    "domains/sim/fem::nonlinear",
                    BackendMaturity::Integrated,
                    "Matrix-free finite-strain hyperelastic 3D tet FEM solver powered by numerics::nedo",
                    false,
                ),
            ],
            resource_budget: CapabilityBudget {
                max_resolution: [0, 0],
                max_samples_per_pixel: 0,
                max_memory_mb: 1024,
                max_timeout_ms: 60_000,
                max_batch_items: 32,
            },
            permission: PermissionBoundary {
                scope: PermissionScope::Compute,
                requires_explicit_approval: false,
                allow_generative_hallucination: false,
                allowed_modes: vec_str(&["deterministic", "headless"]),
                denied_operations: vec![],
            },
        });

        reg.register(CapabilityDescriptor {
            id: "code_intel.analyze".into(),
            domain: CapabilityDomain::CodeIntelligence,
            summary: "Perform incremental tree-sitter CST parsing, error recovery, structural folding, and semantic call-graph indexing.".into(),
            supported_formats: vec_str(&["rs", "py", "json"]),
            supported_features: vec_str(&[
                "incremental_cst",
                "syntax_error_recovery",
                "fold_ranges",
                "symbol_index",
                "dead_function_bfs",
            ]),
            parameters: vec![
                param("language", "string", false, "Source language", &["rust", "python", "json"], None, None),
                param("source", "string", false, "Source code text to parse or index", &[], None, None),
            ],
            backends: vec![
                backend(
                    "tree_sitter_cst",
                    "tree-sitter 0.27.2 CST",
                    "MIT",
                    "domains/dev/code-editor::cst",
                    BackendMaturity::Integrated,
                    "Incremental concrete syntax tree parser, fold extractor, and error span collector",
                    true,
                ),
                backend(
                    "tree_sitter_index",
                    "tree-sitter SemanticIndex",
                    "MIT",
                    "domains/dev/semantic-index::cst_index",
                    BackendMaturity::Integrated,
                    "CST-backed multi-file symbol definitions, references, and call-graph reachability",
                    false,
                ),
            ],
            resource_budget: CapabilityBudget {
                max_resolution: [0, 0],
                max_samples_per_pixel: 0,
                max_memory_mb: 256,
                max_timeout_ms: 10_000,
                max_batch_items: 256,
            },
            permission: PermissionBoundary {
                scope: PermissionScope::ReadOnly,
                requires_explicit_approval: false,
                allow_generative_hallucination: false,
                allowed_modes: vec_str(&["read_only", "deterministic"]),
                denied_operations: vec![],
            },
        });

        reg.register(CapabilityDescriptor {
            id: "nodegraph.execute_wasm".into(),
            domain: CapabilityDomain::NodeGraph,
            summary: "Execute fuel-metered, memory-isolated WebAssembly nodegraph plugin modules via wasmi.".into(),
            supported_formats: vec_str(&["wasm", "json"]),
            supported_features: vec_str(&[
                "fuel_metered",
                "memory_isolated",
                "deterministic_sandbox",
                "precompiled_module",
            ]),
            parameters: vec![
                param("export_name", "string", false, "Exported WASM function name", &[], None, None),
                param("max_fuel", "integer", false, "Instruction fuel budget", &[], Some(1.0), Some(10_000_000.0)),
            ],
            backends: vec![backend(
                "wasmi_sandbox",
                "wasmi",
                "MIT OR Apache-2.0",
                "platform/nodegraph::wasm_sandbox",
                BackendMaturity::Integrated,
                "Pure-Rust bytecode WASM interpreter enforcing fuel and linear memory bounds",
                true,
            )],
            resource_budget: CapabilityBudget {
                max_resolution: [0, 0],
                max_samples_per_pixel: 0,
                max_memory_mb: 128,
                max_timeout_ms: 5_000,
                max_batch_items: 64,
            },
            permission: PermissionBoundary {
                scope: PermissionScope::Compute,
                requires_explicit_approval: false,
                allow_generative_hallucination: false,
                allowed_modes: vec_str(&["sandboxed", "deterministic"]),
                denied_operations: vec_str(&["host_fs_access", "network_access"]),
            },
        });

        reg
    }

    pub fn register(&mut self, desc: CapabilityDescriptor) {
        self.capabilities.insert(desc.id.clone(), desc);
    }

    pub fn get(&self, id: &str) -> Option<&CapabilityDescriptor> {
        self.capabilities.get(id)
    }

    pub fn find_backend(&self, capability_id: &str, backend_id: &str) -> Option<&BackendDescriptor> {
        self.capabilities
            .get(capability_id)?
            .backends
            .iter()
            .find(|b| b.id == backend_id)
    }

    pub fn default_backend(&self, capability_id: &str) -> Option<&BackendDescriptor> {
        let cap = self.capabilities.get(capability_id)?;
        cap.backends
            .iter()
            .find(|b| b.is_default)
            .or_else(|| cap.backends.first())
    }

    pub fn all_backends(&self) -> Vec<(&str, &BackendDescriptor)> {
        let mut out = Vec::new();
        for (cap_id, desc) in &self.capabilities {
            for b in &desc.backends {
                out.push((cap_id.as_str(), b));
            }
        }
        out
    }

    pub fn by_domain(&self, domain: CapabilityDomain) -> Vec<&CapabilityDescriptor> {
        self.capabilities
            .values()
            .filter(|c| c.domain == domain)
            .collect()
    }

    pub fn filter_domain(&self, domain: Option<CapabilityDomain>) -> Self {
        let mut filtered = Self {
            schema_version: self.schema_version.clone(),
            registry_id: self.registry_id.clone(),
            capabilities: BTreeMap::new(),
        };
        for (k, v) in &self.capabilities {
            if domain.is_none_or(|d| v.domain == d) {
                filtered.capabilities.insert(k.clone(), v.clone());
            }
        }
        filtered
    }

    pub fn domains(&self) -> Vec<CapabilityDomain> {
        let mut seen = Vec::new();
        for d in CapabilityDomain::all() {
            if self.capabilities.values().any(|c| c.domain == d) {
                seen.push(d);
            }
        }
        seen
    }

    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "schema_version".into(),
            JsonValue::String(self.schema_version.clone()),
        );
        map.insert(
            "registry_id".into(),
            JsonValue::String(self.registry_id.clone()),
        );
        let mut caps = BTreeMap::new();
        for (id, desc) in &self.capabilities {
            caps.insert(id.clone(), desc.to_json_value());
        }
        map.insert("capabilities".into(), JsonValue::Object(caps));
        JsonValue::Object(map)
    }

    pub fn from_json_value(val: &JsonValue) -> Result<Self, AgentError> {
        let map = val.req_object()?;
        let schema_version = obj_req_str(map, "schema_version")?.to_string();
        if schema_version != CAPABILITY_SCHEMA_VERSION {
            return Err(AgentError::UnsupportedSchemaVersion(schema_version));
        }
        let registry_id = obj_opt_str(map, "registry_id")?
            .unwrap_or_else(|| "broadsword.agent_api.v1".to_string());
        let caps_obj = obj_req(map, "capabilities")?.req_object()?;
        let mut capabilities = BTreeMap::new();
        for (id, item) in caps_obj {
            let desc = CapabilityDescriptor::from_json_value(item)?;
            capabilities.insert(id.clone(), desc);
        }
        Ok(Self {
            schema_version,
            registry_id,
            capabilities,
        })
    }

    pub fn to_json(&self) -> Result<String, AgentError> {
        to_json_canonical(&self.to_json_value())
    }

    pub fn to_json_pretty(&self) -> Result<String, AgentError> {
        to_json_pretty(&self.to_json_value())
    }

    pub fn from_json(json: &str) -> Result<Self, AgentError> {
        let val = parse_json(json)?;
        Self::from_json_value(&val)
    }
}

fn vec_str(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn backend(
    id: &str,
    provider: &str,
    license: &str,
    crate_path: &str,
    maturity: BackendMaturity,
    summary: &str,
    is_default: bool,
) -> BackendDescriptor {
    BackendDescriptor {
        id: id.to_string(),
        provider: provider.to_string(),
        license: license.to_string(),
        crate_path: crate_path.to_string(),
        maturity,
        summary: summary.to_string(),
        is_default,
    }
}

fn param(
    name: &str,
    param_type: &str,
    required: bool,
    description: &str,
    allowed_values: &[&str],
    min_value: Option<f64>,
    max_value: Option<f64>,
) -> ParameterSpec {
    ParameterSpec {
        name: name.to_string(),
        param_type: param_type.to_string(),
        required,
        description: description.to_string(),
        allowed_values: vec_str(allowed_values),
        min_value,
        max_value,
    }
}
