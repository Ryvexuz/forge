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

/// Maximum decoded WASM binary payload size accepted by `nodegraph.execute_wasm` (256 KiB).
pub const MAX_WASM_PAYLOAD_BYTES: usize = 262_144;
/// Maximum instruction fuel ceiling enforced by `nodegraph.execute_wasm`.
pub const MAX_WASM_FUEL_CEILING: u64 = 1_000_000;
/// Maximum linear memory ceiling enforced by `nodegraph.execute_wasm` (16 MiB).
pub const MAX_WASM_MEMORY_BYTES: usize = 16 * 1024 * 1024;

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
                param("aovs", "string[]", true, "Unique auxiliary outputs for InvokeRender", &["albedo", "normal", "beauty", "radiance"], None, None),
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
                    false,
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
                    true,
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
                    false,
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
                    true,
                ),
                backend(
                    "neural_gated",
                    "Policy-Gated Generative Upscaler",
                    "FirstParty",
                    "platform/mediaio::upscale",
                    BackendMaturity::Evaluated,
                    "Reserved generative enhancement slot. No executable backend is installed.",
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
            summary: "Inspect assets, SHA-256 hashes and dependency edges. The rkyv_lz4 snapshot action writes an asset unless dry_run is true.".into(),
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
                param("nodes", "integer", false, "CSR graph node count for rkyv/lz4 snapshot", &[], Some(3.0), Some(1024.0)),
                param("output_uri", "string", false, "Destination AssetDb URI for rkyv/lz4 snapshot", &[], None, None),
            ],
            backends: vec![
                backend(
                    "rkyv_lz4",
                    "rkyv 0.8 + lz4_flex",
                    "MIT",
                    "core/asset-db::codec",
                    BackendMaturity::Integrated,
                    "Bytecheck-validated zero-copy rkyv + decompression-guarded LZ4 snapshot codec",
                    false,
                ),
                backend(
                    "bsdb_v1",
                    "AssetDb / DerivedCache",
                    "FirstParty",
                    "core/asset-db",
                    BackendMaturity::Integrated,
                    "Content-addressed AssetDb and PackedCsrGraph dependency DAG store",
                    true,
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
                // The capability covers both pure queries and a snapshot writer.
                // The individual provider contracts narrow this upper bound.
                scope: PermissionScope::SceneMutate,
                requires_explicit_approval: false,
                allow_generative_hallucination: false,
                allowed_modes: vec_str(&["read_only", "snapshot_publish"]),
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
                param("size", "integer", false, "Problem dimension, FFT length, or fairing grid size", &[], Some(2.0), Some(16384.0)),
                param("iters", "integer", false, "Iteration count for mesh fairing pilot", &[], Some(5.0), Some(300.0)),
                param("stiff_ratio", "number", false, "Anisotropic stiffness ratio for mesh fairing pilot", &[], Some(1.0), Some(1000.0)),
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
                    BackendMaturity::Evaluated,
                    "Opt-in Neural Deformable Optimizer CPU solver & irregular surface fairing pilot",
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
            summary: "Execute mesh spatial queries on our own tree, robust Shewchuk exact predicates, and meshopt optimization/QEM/meshlets.".into(),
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
                    "spatial_tree",
                    "Broadsword mesh-kernel",
                    "FirstParty",
                    "core/mesh-kernel::spatial",
                    BackendMaturity::Integrated,
                    "f64 tree of boxes over a triangle mesh: closest point, inside or outside, watertight rays, boxes, and GJK/EPA contact",
                    false,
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
                    true,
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
            summary: "Step rigid-body dynamics, joints, and TriMesh/convex collisions via our own bodies engine or BuiltinPgs.".into(),
            supported_formats: vec_str(&["bsbody", "trimesh", "json"]),
            supported_features: vec_str(&[
                "rigid_step",
                "trimesh_collision",
                "continuous_collision_detection",
                "deterministic_replay",
            ]),
            parameters: vec![
                param("steps", "integer", false, "Simulation step count", &[], Some(1.0), Some(5_000.0)),
                param("dt_s", "number", false, "Fixed timestep in seconds (must be finite > 0)", &[], Some(1e-5), Some(0.1)),
                param("drop_height_m", "number", false, "Initial Y-up drop height in meters (must be finite)", &[], None, None),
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
                    "rigid_bodies",
                    "Broadsword bodies",
                    "FirstParty",
                    "domains/physics/rigid-body::own_backend",
                    BackendMaturity::Integrated,
                    "Sweep broadphase + SAT/GJK narrowphase + substepped f32 solver with TriMesh support, stops for fast bodies, and sleep",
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
                param("nx", "integer", false, "Cloth grid X vertices", &[], Some(2.0), Some(24.0)),
                param("ny", "integer", false, "Cloth grid Y vertices", &[], Some(2.0), Some(24.0)),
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
                    BackendMaturity::Evaluated,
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
                    BackendMaturity::Evaluated,
                    "Opt-in matrix-free finite-strain hyperelastic 3D tet FEM solver powered by numerics::nedo",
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
                param("language", "string", false, "Source language", &["rust", "rs", "python", "py", "json"], None, None),
                param("source", "string", false, "Source code text to parse or index", &[], None, None),
                param("apply_incremental_edit", "boolean", false, "Apply an incremental CST edit after initial parse", &[], None, None),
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
                param("a", "number", false, "First f64 input operand (must be finite)", &[], None, None),
                param("b", "number", false, "Second f64 input operand (must be finite)", &[], None, None),
                param("export_name", "string", false, "Exported WASM function name", &[], None, None),
                param("max_fuel", "integer", false, "Instruction fuel budget (1..=1_000_000)", &[], Some(1.0), Some(MAX_WASM_FUEL_CEILING as f64)),
                param("max_memory_bytes", "integer", false, "Linear memory limit in bytes (1..=16 MiB)", &[], Some(1.0), Some(MAX_WASM_MEMORY_BYTES as f64)),
                param("wasm_hex", "hex_bytes", false, "Hex-encoded WASM 1.0 module (max 256 KiB decoded)", &[], None, Some(MAX_WASM_PAYLOAD_BYTES as f64)),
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

        // Studio UI pipelines (`studio_shell/schema.rs`). Parameter names match the
        // inspector fields exactly so one schema drives both the panel and agents.
        let studio_budget = CapabilityBudget {
            max_resolution: [512, 512],
            max_samples_per_pixel: 1024,
            max_memory_mb: 1024,
            max_timeout_ms: 120_000,
            max_batch_items: 1,
        };
        let studio_permission = |scope: PermissionScope| PermissionBoundary {
            scope,
            requires_explicit_approval: false,
            allow_generative_hallucination: false,
            allowed_modes: vec_str(&["deterministic", "headless"]),
            denied_operations: vec_str(&["host_fs_access", "network_access"]),
        };

        reg.register(CapabilityDescriptor {
            id: "cad.brep_solid_and_export".into(),
            domain: CapabilityDomain::Geometry,
            summary: "Build a CAD Studio B-rep solid preset, publish the part and export STEP AP214.".into(),
            supported_formats: vec_str(&["step"]),
            supported_features: vec_str(&["brep_solid_preset", "step_ap214_export", "part_publish"]),
            parameters: vec![
                param("solid_kind", "string", true, "B-Rep solid preset", &["filleted_bracket", "flanged_plate", "chamfered_block"], None, None),
                param("length_mm", "number", true, "Box length along CAD X (mm)", &[], Some(1.0), Some(10_000.0)),
                param("fillet_r_mm", "number", false, "Edge fillet radius (mm)", &[], Some(0.0), Some(500.0)),
            ],
            backends: vec![backend(
                "brep_kernel",
                "Broadsword brep-kernel",
                "FirstParty",
                "domains/cad/brep-kernel",
                BackendMaturity::Integrated,
                "Studio CAD preset solid with STEP AP214 export and LiveDocument part publication",
                true,
            )],
            resource_budget: studio_budget.clone(),
            permission: studio_permission(PermissionScope::SceneMutate),
        });

        reg.register(CapabilityDescriptor {
            id: "dcc.physics_pathtrace_export".into(),
            domain: CapabilityDomain::Physics,
            summary: "Drop a published CAD box with rigid-body physics, path trace the rest pose and export an ACES display PNG.".into(),
            supported_formats: vec_str(&["png"]),
            supported_features: vec_str(&["rigid_body_drop", "path_traced_still", "joint_atrous_denoise", "aces_display_png"]),
            parameters: vec![
                param("samples_per_pixel", "integer", true, "Path tracer samples per pixel", &[], Some(1.0), Some(1024.0)),
                param("denoise", "boolean", false, "Joint A-Trous denoise", &[], None, None),
            ],
            backends: vec![backend(
                "path_tracer_cpu",
                "Broadsword path-tracer + rigid-body",
                "FirstParty",
                "host/desktop-studio::capability_pipeline",
                BackendMaturity::Integrated,
                "CAD part -> rigid-body drop -> CPU path tracer -> optional denoise -> ACES PNG",
                true,
            )],
            resource_budget: studio_budget.clone(),
            permission: studio_permission(PermissionScope::SceneMutate),
        });

        reg.register(CapabilityDescriptor {
            id: "eda.pcb_drc_and_fab".into(),
            domain: CapabilityDomain::Geometry,
            summary: "Run kernel DRC on the EDA Studio board with the requested clearances and publish RS-274X copper and Excellon drill files.".into(),
            supported_formats: vec_str(&["gerber", "excellon"]),
            supported_features: vec_str(&["kernel_drc", "fab_round_trip_verify", "gerber_publish"]),
            parameters: vec![
                param("min_clearance_mm", "number", true, "Minimum copper clearance (mm)", &[], Some(0.05), Some(5.0)),
                param("min_edge_clearance_mm", "number", true, "Board edge clearance (mm)", &[], Some(0.05), Some(5.0)),
                param("active_layer", "string", true, "Copper layer reported as the output", &["top", "bottom"], None, None),
            ],
            backends: vec![backend(
                "eda_pcb",
                "Broadsword eda-pcb",
                "FirstParty",
                "domains/eda/eda-pcb",
                BackendMaturity::Integrated,
                "eda-pcb run_drc + export_fab_files with verified fab round trip",
                true,
            )],
            resource_budget: studio_budget.clone(),
            permission: studio_permission(PermissionScope::Compute),
        });

        reg.register(CapabilityDescriptor {
            id: "sim.fem_elasticity_solve".into(),
            domain: CapabilityDomain::Simulation,
            summary: "Solve the Sim Studio linear-elastic tetrahedral beam study and publish the result asset.".into(),
            supported_formats: vec_str(&["fem_study"]),
            supported_features: vec_str(&["linear_elasticity", "tet_mesh", "von_mises_recovery", "beam_reference"]),
            parameters: vec![
                param("load_kn", "number", true, "Tip / end load (kN)", &[], Some(0.1), Some(500.0)),
                param("stiffness_gpa", "number", true, "Young's modulus (GPa)", &[], Some(1.0), Some(1000.0)),
                param("length_m", "number", true, "Span length (m)", &[], Some(0.05), Some(20.0)),
            ],
            backends: vec![backend(
                "fem_tet_linear",
                "Broadsword fem",
                "FirstParty",
                "domains/sim/fem",
                BackendMaturity::Integrated,
                "Sim Studio preset tetrahedral linear-elastic solve with Euler-Bernoulli reference",
                true,
            )],
            resource_budget: studio_budget,
            permission: studio_permission(PermissionScope::Compute),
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
            .max_by(|a, b| a.maturity.cmp(&b.maturity).then_with(|| b.id.cmp(&a.id)))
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

/// Bounds enforcement policy for numeric parameters in a [`CapabilityContract`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BoundsPolicy {
    Unbounded,
    StrictReject,
    ClampFinite,
}

impl BoundsPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unbounded => "unbounded",
            Self::StrictReject => "strict_reject",
            Self::ClampFinite => "clamp_finite",
        }
    }
}

/// Typed validated parameter value produced by [`CapabilityContract::validate`].
#[derive(Debug, Clone, PartialEq)]
pub enum ParamValue {
    String(String),
    Int(i64),
    U64(u64),
    Float(f64),
    Bool(bool),
    Bytes(Vec<u8>),
    StringArray(Vec<String>),
}

impl ParamValue {
    pub fn to_json_value(&self) -> JsonValue {
        match self {
            Self::String(s) => JsonValue::String(s.clone()),
            Self::Int(i) => JsonValue::Int(*i),
            Self::U64(u) => JsonValue::Int(*u as i64),
            Self::Float(f) => JsonValue::Float(*f),
            Self::Bool(b) => JsonValue::Bool(*b),
            Self::Bytes(b) => JsonValue::String(format!("<{} bytes>", b.len())),
            Self::StringArray(items) => str_list_json(items),
        }
    }
}

/// Strict, type-checked parameter bundle produced by [`CapabilityContract::validate`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ValidatedParams {
    values: BTreeMap<String, ParamValue>,
}

impl ValidatedParams {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, key: impl Into<String>, value: ParamValue) {
        self.values.insert(key.into(), value);
    }

    pub fn get(&self, key: &str) -> Option<&ParamValue> {
        self.values.get(key)
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        match self.values.get(key) {
            Some(ParamValue::String(s)) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn req_str(&self, key: &str) -> Result<&str, AgentError> {
        self.get_str(key).ok_or_else(|| {
            AgentError::ValidationFailed(format!("missing validated string parameter '{key}'"))
        })
    }

    pub fn get_u64(&self, key: &str) -> Option<u64> {
        match self.values.get(key) {
            Some(ParamValue::U64(v)) => Some(*v),
            Some(ParamValue::Int(i)) if *i >= 0 => Some(*i as u64),
            _ => None,
        }
    }

    pub fn req_u64(&self, key: &str) -> Result<u64, AgentError> {
        self.get_u64(key).ok_or_else(|| {
            AgentError::ValidationFailed(format!("missing validated u64 parameter '{key}'"))
        })
    }

    pub fn get_usize(&self, key: &str) -> Option<usize> {
        self.get_u64(key).and_then(|v| usize::try_from(v).ok())
    }

    pub fn req_usize(&self, key: &str) -> Result<usize, AgentError> {
        self.get_usize(key).ok_or_else(|| {
            AgentError::ValidationFailed(format!("missing validated usize parameter '{key}'"))
        })
    }

    pub fn get_f64(&self, key: &str) -> Option<f64> {
        match self.values.get(key) {
            Some(ParamValue::Float(v)) => Some(*v),
            _ => None,
        }
    }

    pub fn req_f64(&self, key: &str) -> Result<f64, AgentError> {
        self.get_f64(key).ok_or_else(|| {
            AgentError::ValidationFailed(format!("missing validated float parameter '{key}'"))
        })
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        match self.values.get(key) {
            Some(ParamValue::Bool(b)) => Some(*b),
            _ => None,
        }
    }

    pub fn req_bool(&self, key: &str) -> Result<bool, AgentError> {
        self.get_bool(key).ok_or_else(|| {
            AgentError::ValidationFailed(format!("missing validated bool parameter '{key}'"))
        })
    }

    pub fn get_bytes(&self, key: &str) -> Option<&[u8]> {
        match self.values.get(key) {
            Some(ParamValue::Bytes(b)) => Some(b.as_slice()),
            _ => None,
        }
    }

    pub fn req_bytes(&self, key: &str) -> Result<&[u8], AgentError> {
        self.get_bytes(key).ok_or_else(|| {
            AgentError::ValidationFailed(format!("missing validated bytes parameter '{key}'"))
        })
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &ParamValue)> {
        self.values.iter().map(|(k, v)| (k.as_str(), v))
    }
}

/// Machine-readable parameter contract with strict validation, default, and bounds semantics.
#[derive(Debug, Clone, PartialEq)]
pub struct ContractParameter {
    pub spec: ParameterSpec,
    pub default_value: Option<ParamValue>,
    pub bounds_policy: BoundsPolicy,
    pub exclusive_min: Option<f64>,
    pub clamp_min: Option<f64>,
    pub clamp_max: Option<f64>,
    pub require_finite: bool,
    pub max_decoded_bytes: Option<usize>,
    pub case_insensitive_enum: bool,
}

impl ContractParameter {
    pub fn uint_clamped(
        name: &str,
        description: &str,
        default: u64,
        clamp_min: u64,
        clamp_max: u64,
    ) -> Self {
        Self {
            spec: param(
                name,
                "integer",
                false,
                description,
                &[],
                Some(clamp_min as f64),
                Some(clamp_max as f64),
            ),
            default_value: Some(ParamValue::U64(default)),
            bounds_policy: BoundsPolicy::ClampFinite,
            exclusive_min: None,
            clamp_min: Some(clamp_min as f64),
            clamp_max: Some(clamp_max as f64),
            require_finite: true,
            max_decoded_bytes: None,
            case_insensitive_enum: false,
        }
    }

    pub fn uint_strict(
        name: &str,
        description: &str,
        default: u64,
        min: u64,
        max: u64,
    ) -> Self {
        Self {
            spec: param(
                name,
                "integer",
                false,
                description,
                &[],
                Some(min as f64),
                Some(max as f64),
            ),
            default_value: Some(ParamValue::U64(default)),
            bounds_policy: BoundsPolicy::StrictReject,
            exclusive_min: None,
            clamp_min: None,
            clamp_max: None,
            require_finite: true,
            max_decoded_bytes: None,
            case_insensitive_enum: false,
        }
    }

    pub fn float_finite(name: &str, description: &str, default: f64) -> Self {
        Self {
            spec: param(name, "number", false, description, &[], None, None),
            default_value: Some(ParamValue::Float(default)),
            bounds_policy: BoundsPolicy::Unbounded,
            exclusive_min: None,
            clamp_min: None,
            clamp_max: None,
            require_finite: true,
            max_decoded_bytes: None,
            case_insensitive_enum: false,
        }
    }

    pub fn float_clamped(
        name: &str,
        description: &str,
        default: f64,
        clamp_min: f64,
        clamp_max: f64,
    ) -> Self {
        Self {
            spec: param(
                name,
                "number",
                false,
                description,
                &[],
                Some(clamp_min),
                Some(clamp_max),
            ),
            default_value: Some(ParamValue::Float(default)),
            bounds_policy: BoundsPolicy::ClampFinite,
            exclusive_min: None,
            clamp_min: Some(clamp_min),
            clamp_max: Some(clamp_max),
            require_finite: true,
            max_decoded_bytes: None,
            case_insensitive_enum: false,
        }
    }

    pub fn float_positive_clamped(
        name: &str,
        description: &str,
        default: f64,
        clamp_min: f64,
        clamp_max: f64,
    ) -> Self {
        Self {
            spec: param(
                name,
                "number",
                false,
                description,
                &[],
                Some(clamp_min),
                Some(clamp_max),
            ),
            default_value: Some(ParamValue::Float(default)),
            bounds_policy: BoundsPolicy::ClampFinite,
            exclusive_min: Some(0.0),
            clamp_min: Some(clamp_min),
            clamp_max: Some(clamp_max),
            require_finite: true,
            max_decoded_bytes: None,
            case_insensitive_enum: false,
        }
    }

    pub fn string_opt(name: &str, description: &str, default: &str) -> Self {
        Self {
            spec: param(name, "string", false, description, &[], None, None),
            default_value: Some(ParamValue::String(default.to_string())),
            bounds_policy: BoundsPolicy::Unbounded,
            exclusive_min: None,
            clamp_min: None,
            clamp_max: None,
            require_finite: false,
            max_decoded_bytes: None,
            case_insensitive_enum: false,
        }
    }

    pub fn string_enum(
        name: &str,
        description: &str,
        default: &str,
        allowed: &[&str],
    ) -> Self {
        Self {
            spec: param(name, "string", false, description, allowed, None, None),
            default_value: Some(ParamValue::String(default.to_string())),
            bounds_policy: BoundsPolicy::StrictReject,
            exclusive_min: None,
            clamp_min: None,
            clamp_max: None,
            require_finite: false,
            max_decoded_bytes: None,
            case_insensitive_enum: true,
        }
    }

    pub fn bool_opt(name: &str, description: &str, default: bool) -> Self {
        Self {
            spec: param(name, "boolean", false, description, &[], None, None),
            default_value: Some(ParamValue::Bool(default)),
            bounds_policy: BoundsPolicy::Unbounded,
            exclusive_min: None,
            clamp_min: None,
            clamp_max: None,
            require_finite: false,
            max_decoded_bytes: None,
            case_insensitive_enum: false,
        }
    }

    pub fn hex_bytes_opt(
        name: &str,
        description: &str,
        default_bytes: &[u8],
        max_decoded_bytes: usize,
    ) -> Self {
        Self {
            spec: param(
                name,
                "hex_bytes",
                false,
                description,
                &[],
                Some(0.0),
                Some(max_decoded_bytes as f64),
            ),
            default_value: Some(ParamValue::Bytes(default_bytes.to_vec())),
            bounds_policy: BoundsPolicy::StrictReject,
            exclusive_min: None,
            clamp_min: None,
            clamp_max: None,
            require_finite: false,
            max_decoded_bytes: Some(max_decoded_bytes),
            case_insensitive_enum: false,
        }
    }

    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("spec".into(), self.spec.to_json_value());
        map.insert(
            "bounds_policy".into(),
            JsonValue::String(self.bounds_policy.as_str().to_string()),
        );
        map.insert(
            "require_finite".into(),
            JsonValue::Bool(self.require_finite),
        );
        map.insert(
            "exclusive_min".into(),
            self.exclusive_min.map_or(JsonValue::Null, JsonValue::Float),
        );
        map.insert(
            "clamp_min".into(),
            self.clamp_min.map_or(JsonValue::Null, JsonValue::Float),
        );
        map.insert(
            "clamp_max".into(),
            self.clamp_max.map_or(JsonValue::Null, JsonValue::Float),
        );
        map.insert(
            "max_decoded_bytes".into(),
            self.max_decoded_bytes
                .map_or(JsonValue::Null, |b| JsonValue::Int(b as i64)),
        );
        map.insert(
            "default".into(),
            self.default_value
                .as_ref()
                .map_or(JsonValue::Null, ParamValue::to_json_value),
        );
        JsonValue::Object(map)
    }

    fn validate_value(&self, raw: &JsonValue) -> Result<ParamValue, AgentError> {
        let key = &self.spec.name;
        match self.spec.param_type.as_str() {
            "integer" => {
                let is_unsigned = self.spec.min_value.is_some_and(|m| m >= 0.0);
                if is_unsigned {
                    let val = raw.req_u64().map_err(|_| {
                        AgentError::ValidationFailed(format!(
                            "parameter '{key}' must be a non-negative integer"
                        ))
                    })?;
                    match self.bounds_policy {
                        BoundsPolicy::StrictReject => {
                            let min_u = self.spec.min_value.map_or(0, |m| m as u64);
                            let max_u = self.spec.max_value.map_or(u64::MAX, |m| m as u64);
                            if val < min_u || val > max_u {
                                return Err(AgentError::ValidationFailed(format!(
                                    "parameter '{key}' must be in {min_u}..={max_u}, got {val}"
                                )));
                            }
                            Ok(ParamValue::U64(val))
                        }
                        BoundsPolicy::ClampFinite => {
                            let lo = self.clamp_min.map_or(0, |m| m as u64);
                            let hi = self.clamp_max.map_or(u64::MAX, |m| m as u64);
                            Ok(ParamValue::U64(val.clamp(lo, hi)))
                        }
                        BoundsPolicy::Unbounded => Ok(ParamValue::U64(val)),
                    }
                } else {
                    let val = raw.req_i64().map_err(|_| {
                        AgentError::ValidationFailed(format!(
                            "parameter '{key}' must be an integer"
                        ))
                    })?;
                    match self.bounds_policy {
                        BoundsPolicy::StrictReject => {
                            let min_i = self.spec.min_value.map_or(i64::MIN, |m| m as i64);
                            let max_i = self.spec.max_value.map_or(i64::MAX, |m| m as i64);
                            if val < min_i || val > max_i {
                                return Err(AgentError::ValidationFailed(format!(
                                    "parameter '{key}' must be in {min_i}..={max_i}, got {val}"
                                )));
                            }
                            Ok(ParamValue::Int(val))
                        }
                        BoundsPolicy::ClampFinite => {
                            let lo = self.clamp_min.map_or(i64::MIN, |m| m as i64);
                            let hi = self.clamp_max.map_or(i64::MAX, |m| m as i64);
                            Ok(ParamValue::Int(val.clamp(lo, hi)))
                        }
                        BoundsPolicy::Unbounded => Ok(ParamValue::Int(val)),
                    }
                }
            }
            "number" => {
                let val = raw.req_f64().map_err(|_| {
                    AgentError::ValidationFailed(format!(
                        "parameter '{key}' must be a finite number"
                    ))
                })?;
                if self.require_finite && !val.is_finite() {
                    return Err(AgentError::ValidationFailed(format!(
                        "parameter '{key}' must be finite"
                    )));
                }
                if let Some(ex_min) = self.exclusive_min
                    && val <= ex_min
                {
                    return Err(AgentError::ValidationFailed(format!(
                        "parameter '{key}' must be > {ex_min}"
                    )));
                }
                match self.bounds_policy {
                    BoundsPolicy::StrictReject => {
                        if let Some(min_v) = self.spec.min_value
                            && val < min_v
                        {
                            return Err(AgentError::ValidationFailed(format!(
                                "parameter '{key}' must be >= {min_v}, got {val}"
                            )));
                        }
                        if let Some(max_v) = self.spec.max_value
                            && val > max_v
                        {
                            return Err(AgentError::ValidationFailed(format!(
                                "parameter '{key}' must be <= {max_v}, got {val}"
                            )));
                        }
                        Ok(ParamValue::Float(val))
                    }
                    BoundsPolicy::ClampFinite => {
                        let lo = self.clamp_min.unwrap_or(f64::NEG_INFINITY);
                        let hi = self.clamp_max.unwrap_or(f64::INFINITY);
                        Ok(ParamValue::Float(val.clamp(lo, hi)))
                    }
                    BoundsPolicy::Unbounded => Ok(ParamValue::Float(val)),
                }
            }
            "boolean" => {
                let b = raw.req_bool().map_err(|_| {
                    AgentError::ValidationFailed(format!("parameter '{key}' must be a boolean"))
                })?;
                Ok(ParamValue::Bool(b))
            }
            "string" => {
                let s = raw.req_str().map_err(|_| {
                    AgentError::ValidationFailed(format!("parameter '{key}' must be a string"))
                })?;
                if !self.spec.allowed_values.is_empty() {
                    let matched = if self.case_insensitive_enum {
                        let lower = s.to_ascii_lowercase();
                        self.spec
                            .allowed_values
                            .iter()
                            .any(|v| v.to_ascii_lowercase() == lower)
                    } else {
                        self.spec.allowed_values.iter().any(|v| v == s)
                    };
                    if !matched {
                        return Err(AgentError::ValidationFailed(format!(
                            "parameter '{key}' has unsupported value '{s}'"
                        )));
                    }
                }
                Ok(ParamValue::String(s.to_string()))
            }
            "hex_bytes" => {
                let hex = raw.req_str().map_err(|_| {
                    AgentError::ValidationFailed(format!("parameter '{key}' must be a hex string"))
                })?;
                let clean = hex.trim();
                let max_bytes = self.max_decoded_bytes.unwrap_or(MAX_WASM_PAYLOAD_BYTES);
                if clean.len() > max_bytes.saturating_mul(2) {
                    return Err(AgentError::ValidationFailed(format!(
                        "parameter '{key}' WASM payload exceeds MAX_WASM_PAYLOAD_BYTES ({max_bytes} bytes)"
                    )));
                }
                let decoded = decode_hex_bytes(key, clean)?;
                if decoded.len() > max_bytes {
                    return Err(AgentError::ValidationFailed(format!(
                        "parameter '{key}' WASM payload ({} bytes) exceeds MAX_WASM_PAYLOAD_BYTES ({max_bytes} bytes)",
                        decoded.len()
                    )));
                }
                Ok(ParamValue::Bytes(decoded))
            }
            "string[]" => {
                let arr = raw.req_array().map_err(|_| {
                    AgentError::ValidationFailed(format!(
                        "parameter '{key}' must be an array of strings"
                    ))
                })?;
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    out.push(
                        item.req_str()
                            .map_err(|_| {
                                AgentError::ValidationFailed(format!(
                                    "parameter '{key}' elements must be strings"
                                ))
                            })?
                            .to_string(),
                    );
                }
                Ok(ParamValue::StringArray(out))
            }
            other => Err(AgentError::ValidationFailed(format!(
                "unsupported parameter type '{other}' for '{key}'"
            ))),
        }
    }
}

fn decode_hex_bytes(key: &str, hex: &str) -> Result<Vec<u8>, AgentError> {
    let clean = hex.trim();
    if !clean.len().is_multiple_of(2) {
        return Err(AgentError::ValidationFailed(format!(
            "parameter '{key}' hex string must have even length"
        )));
    }
    let mut out = Vec::with_capacity(clean.len() / 2);
    for pair in clean.as_bytes().as_chunks::<2>().0 {
        let s = std::str::from_utf8(pair).map_err(|_| {
            AgentError::ValidationFailed(format!("invalid UTF-8 in parameter '{key}'"))
        })?;
        let byte = u8::from_str_radix(s, 16).map_err(|_| {
            AgentError::ValidationFailed(format!("invalid hex byte in parameter '{key}'"))
        })?;
        out.push(byte);
    }
    Ok(out)
}

/// Output metric/detail field specification inside a [`CapabilityContract`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputFieldSpec {
    pub name: String,
    pub field_type: String,
    pub description: String,
}

impl OutputFieldSpec {
    pub fn new(name: &str, field_type: &str, description: &str) -> Self {
        Self {
            name: name.to_string(),
            field_type: field_type.to_string(),
            description: description.to_string(),
        }
    }

    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("name".into(), JsonValue::String(self.name.clone()));
        map.insert("field_type".into(), JsonValue::String(self.field_type.clone()));
        map.insert(
            "description".into(),
            JsonValue::String(self.description.clone()),
        );
        JsonValue::Object(map)
    }
}

/// Machine-readable output contract for a [`CapabilityProvider`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputShapeSpec {
    pub payload_kind: String,
    pub metrics: Vec<OutputFieldSpec>,
    pub details: Vec<OutputFieldSpec>,
    pub produces_output_uri: bool,
}

impl OutputShapeSpec {
    pub fn backend_report(
        metrics: Vec<OutputFieldSpec>,
        details: Vec<OutputFieldSpec>,
        produces_output_uri: bool,
    ) -> Self {
        Self {
            payload_kind: "backend_completed".to_string(),
            metrics,
            details,
            produces_output_uri,
        }
    }

    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "payload_kind".into(),
            JsonValue::String(self.payload_kind.clone()),
        );
        map.insert(
            "metrics".into(),
            JsonValue::Array(self.metrics.iter().map(OutputFieldSpec::to_json_value).collect()),
        );
        map.insert(
            "details".into(),
            JsonValue::Array(self.details.iter().map(OutputFieldSpec::to_json_value).collect()),
        );
        map.insert(
            "produces_output_uri".into(),
            JsonValue::Bool(self.produces_output_uri),
        );
        JsonValue::Object(map)
    }
}

/// Complete machine-readable contract for a concrete `(capability_id, backend_id)` provider.
#[derive(Debug, Clone, PartialEq)]
pub struct CapabilityContract {
    pub capability_id: String,
    pub backend_id: String,
    pub domain: CapabilityDomain,
    pub backend: BackendDescriptor,
    pub actions: Vec<String>,
    pub parameters: Vec<ContractParameter>,
    pub output_shape: OutputShapeSpec,
    pub error_codes: Vec<String>,
    pub resource_budget: CapabilityBudget,
    pub permission: PermissionBoundary,
    pub security_policies: Vec<String>,
}

impl CapabilityContract {
    /// Strictly validate raw JSON parameters against this contract.
    ///
    /// Rejects unknown keys, wrong types, non-finite floats, and out-of-bounds strict values
    /// with `AgentError::ValidationFailed` naming the offending parameter key.
    pub fn validate(&self, raw: &BTreeMap<String, JsonValue>) -> Result<ValidatedParams, AgentError> {
        for key in raw.keys() {
            if !self.parameters.iter().any(|p| p.spec.name == *key) {
                return Err(AgentError::ValidationFailed(format!(
                    "unknown parameter '{key}'"
                )));
            }
        }

        let mut validated = ValidatedParams::new();
        for param in &self.parameters {
            match raw.get(&param.spec.name) {
                Some(raw_val) => {
                    let parsed = param.validate_value(raw_val)?;
                    validated.insert(param.spec.name.clone(), parsed);
                }
                None => {
                    if param.spec.required {
                        return Err(AgentError::ValidationFailed(format!(
                            "missing required parameter '{}'",
                            param.spec.name
                        )));
                    }
                    if let Some(default_val) = &param.default_value {
                        validated.insert(param.spec.name.clone(), default_val.clone());
                    }
                }
            }
        }
        if self.output_shape.produces_output_uri
            && let Some(uri) = validated.get_str("output_uri")
            && (uri.trim().is_empty() || uri.contains('\0'))
        {
            return Err(AgentError::ValidationFailed(
                "output_uri must be nonblank and contain no NUL".into(),
            ));
        }
        Ok(validated)
    }

    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "capability_id".into(),
            JsonValue::String(self.capability_id.clone()),
        );
        map.insert("backend_id".into(), JsonValue::String(self.backend_id.clone()));
        map.insert(
            "domain".into(),
            JsonValue::String(self.domain.as_str().to_string()),
        );
        map.insert("backend".into(), self.backend.to_json_value());
        map.insert("actions".into(), str_list_json(&self.actions));
        map.insert(
            "parameters".into(),
            JsonValue::Array(
                self.parameters
                    .iter()
                    .map(ContractParameter::to_json_value)
                    .collect(),
            ),
        );
        map.insert("output_shape".into(), self.output_shape.to_json_value());
        map.insert("error_codes".into(), str_list_json(&self.error_codes));
        map.insert("resource_budget".into(), self.resource_budget.to_json_value());
        map.insert("permission".into(), self.permission.to_json_value());
        map.insert(
            "security_policies".into(),
            str_list_json(&self.security_policies),
        );
        JsonValue::Object(map)
    }
}

/// Structured execution result emitted by a [`CapabilityProvider`].
#[derive(Debug, Clone, PartialEq)]
pub struct CapabilityOutcome {
    pub capability_id: String,
    pub backend_id: String,
    pub provider: String,
    pub maturity: BackendMaturity,
    pub metrics: BTreeMap<String, f64>,
    pub details: BTreeMap<String, String>,
    pub output_uri: Option<String>,
    pub is_software_fallback: bool,
    pub backend_label: String,
}

impl CapabilityOutcome {
    pub fn from_contract(contract: &CapabilityContract) -> Self {
        Self {
            capability_id: contract.capability_id.clone(),
            backend_id: contract.backend_id.clone(),
            provider: contract.backend.provider.clone(),
            maturity: contract.backend.maturity,
            metrics: BTreeMap::new(),
            details: BTreeMap::new(),
            output_uri: None,
            is_software_fallback: false,
            backend_label: contract.backend.provider.clone(),
        }
    }

    pub fn into_report(self, action: impl Into<String>) -> crate::protocol::BackendExecutionReport {
        crate::protocol::BackendExecutionReport {
            capability_id: self.capability_id,
            backend_id: self.backend_id,
            provider: self.provider,
            maturity: self.maturity,
            action: action.into(),
            metrics: self.metrics,
            details: self.details,
            output_uri: self.output_uri,
            is_software_fallback: self.is_software_fallback,
            backend_label: self.backend_label,
        }
    }
}

/// Object-safe provider interface replacing monolithic `(capability_id, backend_id)` match arms.
pub trait CapabilityProvider: Send + Sync {
    fn capability_id(&self) -> &'static str;
    fn backend_id(&self) -> &'static str;
    fn contract(&self) -> &CapabilityContract;
    fn execute(&self, params: &ValidatedParams) -> Result<CapabilityOutcome, AgentError>;

    /// Executes with access to the caller's [`AgentSession`] and `dry_run` flag.
    ///
    /// Stateless domain providers inherit the default implementation delegating to [`Self::execute`].
    fn execute_in_session(
        &self,
        _session: &mut crate::AgentSession,
        _dry_run: bool,
        params: &ValidatedParams,
    ) -> Result<CapabilityOutcome, AgentError> {
        self.execute(params)
    }
}

/// Deterministic `BTreeMap`-ordered registry of concrete [`CapabilityProvider`] implementations.
#[derive(Default)]
pub struct ProviderRegistry {
    providers: BTreeMap<String, BTreeMap<String, Box<dyn CapabilityProvider>>>,
}

impl fmt::Debug for ProviderRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys: Vec<(&str, Vec<&str>)> = self
            .providers
            .iter()
            .map(|(cap, backends)| (cap.as_str(), backends.keys().map(String::as_str).collect()))
            .collect();
        f.debug_struct("ProviderRegistry")
            .field("providers", &keys)
            .finish()
    }
}

impl ProviderRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, provider: Box<dyn CapabilityProvider>) -> Result<(), AgentError> {
        let cap_id = provider.capability_id().to_string();
        let backend_id = provider.backend_id().to_string();
        let contract = provider.contract();
        if contract.capability_id != cap_id
            || contract.backend_id != backend_id
            || contract.backend.id != backend_id
        {
            return Err(AgentError::ValidationFailed(format!(
                "provider contract identity mismatch for '{cap_id}/{backend_id}'"
            )));
        }
        let by_backend = self.providers.entry(cap_id.clone()).or_default();
        if by_backend.contains_key(&backend_id) {
            return Err(AgentError::ValidationFailed(format!(
                "duplicate provider registration for '{cap_id}/{backend_id}'"
            )));
        }
        by_backend.insert(backend_id, provider);
        Ok(())
    }

    pub fn has_capability(&self, capability_id: &str) -> bool {
        self.providers.contains_key(capability_id)
    }

    pub fn get(&self, capability_id: &str, backend_id: &str) -> Option<&dyn CapabilityProvider> {
        self.providers
            .get(capability_id)?
            .get(backend_id)
            .map(Box::as_ref)
    }

    /// Deterministically selects a provider for `capability_id`:
    /// - When `requested_backend` is `Some(bid)`: exact `bid` match or `UnsupportedCapability`.
    /// - When `requested_backend` is `None`: highest `BackendMaturity`
    ///   (`ProductionQualified` > `Integrated` > `Evaluated`), tie-broken lexicographically by `backend_id`.
    pub fn select(
        &self,
        capability_id: &str,
        requested_backend: Option<&str>,
    ) -> Result<&dyn CapabilityProvider, AgentError> {
        let by_backend = self.providers.get(capability_id).ok_or_else(|| {
            AgentError::UnsupportedCapability(format!(
                "no Layer-3 provider registered for capability '{capability_id}'"
            ))
        })?;
        match requested_backend {
            Some(bid) => by_backend.get(bid).map(Box::as_ref).ok_or_else(|| {
                AgentError::UnsupportedCapability(format!(
                    "backend '{bid}' is not registered for capability '{capability_id}'"
                ))
            }),
            None => {
                let mut best: Option<&dyn CapabilityProvider> = None;
                for candidate in by_backend.values() {
                    let cand = candidate.as_ref();
                    let cand_mat = cand.contract().backend.maturity;
                    match best {
                        None => best = Some(cand),
                        Some(cur) if cand_mat > cur.contract().backend.maturity => {
                            best = Some(cand);
                        }
                        Some(_) => {}
                    }
                }
                best.ok_or_else(|| {
                    AgentError::UnsupportedCapability(format!(
                        "capability '{capability_id}' has no registered providers"
                    ))
                })
            }
        }
    }

    pub fn providers(&self) -> impl Iterator<Item = &dyn CapabilityProvider> {
        self.providers
            .values()
            .flat_map(|m| m.values().map(Box::as_ref))
    }

    pub fn len(&self) -> usize {
        self.providers.values().map(BTreeMap::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn capability_count(&self) -> usize {
        self.providers.len()
    }

    /// Exports the deterministic machine-readable `CAPABILITY_CONTRACT_SPEC.json` document
    /// covering all registered capabilities, provider contracts, WASM limits, selection policy,
    /// and structured error codes.
    pub fn export_contract_spec_json_value(&self, base_registry: &CapabilityRegistry) -> JsonValue {
        let mut root = BTreeMap::new();
        root.insert(
            "spec_version".into(),
            JsonValue::String("broadsword-capability-contract-v1".to_string()),
        );
        root.insert(
            "schema_version".into(),
            JsonValue::String(base_registry.schema_version.clone()),
        );
        root.insert(
            "registry_id".into(),
            JsonValue::String(base_registry.registry_id.clone()),
        );
        root.insert(
            "capability_count".into(),
            JsonValue::Int(base_registry.capabilities.len() as i64),
        );
        root.insert(
            "provider_count".into(),
            JsonValue::Int(self.len() as i64),
        );

        let mut selection = BTreeMap::new();
        selection.insert(
            "structure".into(),
            JsonValue::String("BTreeMap<capability_id, BTreeMap<backend_id, CapabilityProvider>>".into()),
        );
        selection.insert(
            "requested_backend_policy".into(),
            JsonValue::String("exact_match_or_unsupported_capability_error".into()),
        );
        selection.insert(
            "default_selection_policy".into(),
            JsonValue::String(
                "highest_maturity_then_lexicographical_backend_id (ProductionQualified > Integrated > Evaluated)"
                    .into(),
            ),
        );
        selection.insert(
            "honest_maturity_invariant".into(),
            JsonValue::String(
                "zero_production_qualified_until_stage7_qualification".into(),
            ),
        );
        root.insert("selection_policy".into(), JsonValue::Object(selection));

        let mut wasm_ceilings = BTreeMap::new();
        wasm_ceilings.insert(
            "max_wasm_payload_bytes".into(),
            JsonValue::Int(MAX_WASM_PAYLOAD_BYTES as i64),
        );
        wasm_ceilings.insert(
            "max_wasm_fuel_ceiling".into(),
            JsonValue::Int(MAX_WASM_FUEL_CEILING as i64),
        );
        wasm_ceilings.insert(
            "max_wasm_memory_bytes".into(),
            JsonValue::Int(MAX_WASM_MEMORY_BYTES as i64),
        );
        root.insert("wasm_ceilings".into(), JsonValue::Object(wasm_ceilings));

        root.insert("error_codes".into(), canonical_agent_error_codes_json());

        let mut caps_obj = BTreeMap::new();
        for (cap_id, desc) in &base_registry.capabilities {
            let mut cap_entry = BTreeMap::new();
            cap_entry.insert("descriptor".into(), desc.to_json_value());
            let mut provider_contracts = BTreeMap::new();
            if let Some(by_backend) = self.providers.get(cap_id) {
                for (bid, prov) in by_backend {
                    provider_contracts.insert(bid.clone(), prov.contract().to_json_value());
                }
            }
            cap_entry.insert(
                "dispatch_mode".into(),
                JsonValue::String(
                    if provider_contracts.is_empty() {
                        "layer0_or_typed_agent_operation"
                    } else {
                        "provider_registry_and_typed_operation"
                    }
                    .to_string(),
                ),
            );
            cap_entry.insert(
                "provider_contracts".into(),
                JsonValue::Object(provider_contracts),
            );
            caps_obj.insert(cap_id.clone(), JsonValue::Object(caps_obj_wrap(cap_entry)));
        }
        root.insert("capabilities".into(), JsonValue::Object(caps_obj));
        JsonValue::Object(root)
    }

    pub fn export_contract_spec_json_pretty(
        &self,
        base_registry: &CapabilityRegistry,
    ) -> Result<String, AgentError> {
        to_json_pretty(&self.export_contract_spec_json_value(base_registry))
    }
}

fn caps_obj_wrap(map: BTreeMap<String, JsonValue>) -> BTreeMap<String, JsonValue> {
    map
}

pub fn canonical_error_codes() -> Vec<&'static str> {
    vec![
        "budget_exceeded",
        "policy_denied",
        "unknown_entity",
        "validation_failed",
        "unsupported_schema_version",
        "unsupported_capability",
        "serialization_error",
    ]
}

fn canonical_agent_error_codes_json() -> JsonValue {
    let entries = [
        (
            "budget_exceeded",
            "AgentError::BudgetExceeded",
            "Request exceeds command, entity, resolution, SPP, or scale budget.",
            false,
        ),
        (
            "policy_denied",
            "AgentError::PolicyDenied",
            "Operation or fidelity mode blocked by CapabilityPolicy or PolicyBudget.",
            false,
        ),
        (
            "unknown_entity",
            "AgentError::UnknownEntity",
            "Referenced entity ID or AssetDb URI does not exist in session state.",
            false,
        ),
        (
            "validation_failed",
            "AgentError::ValidationFailed",
            "Unknown parameter key, mistyped value, non-finite float, out-of-bounds parameter, or runtime domain failure.",
            false,
        ),
        (
            "unsupported_schema_version",
            "AgentError::UnsupportedSchemaVersion",
            "Request or registry schema_version differs from v1.",
            false,
        ),
        (
            "unsupported_capability",
            "AgentError::UnsupportedCapability",
            "Unknown capability_id, unknown backend_id, or Layer-3 provider unavailable in Layer-0.",
            false,
        ),
        (
            "serialization_error",
            "AgentError::SerializationError",
            "Malformed JSON payload or schema field type mismatch during wire decode.",
            false,
        ),
    ];
    let mut obj = BTreeMap::new();
    for (code, variant, desc, retryable) in entries {
        let mut item = BTreeMap::new();
        item.insert("variant".into(), JsonValue::String(variant.to_string()));
        item.insert("description".into(), JsonValue::String(desc.to_string()));
        item.insert("retryable".into(), JsonValue::Bool(retryable));
        obj.insert(code.to_string(), JsonValue::Object(item));
    }
    JsonValue::Object(obj)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_backend_matches_is_default_flags_across_registry() {
        let reg = CapabilityRegistry::v1_default();
        for (cap_id, desc) in &reg.capabilities {
            let defaults: Vec<&str> = desc
                .backends
                .iter()
                .filter(|b| b.is_default)
                .map(|b| b.id.as_str())
                .collect();
            assert_eq!(
                defaults.len(),
                1,
                "capability '{cap_id}' must declare exactly one is_default backend, found {defaults:?}"
            );
            let selected = reg
                .default_backend(cap_id)
                .expect("default_backend must exist")
                .id
                .as_str();
            assert_eq!(
                defaults[0], selected,
                "capability '{cap_id}' is_default='{}' disagrees with default_backend='{selected}'",
                defaults[0]
            );
        }
    }
}
