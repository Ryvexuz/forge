//! Versioned (`v1`) JSON-serializable `AgentRequest`, `AgentResponse`, `ControlledComparisonSpec`,
//! and structured headless metrics for external AI agent interoperability.

use std::collections::BTreeMap;
use std::str::FromStr;

use crate::AgentError;
use crate::capabilities::{
    BackendMaturity, CAPABILITY_SCHEMA_VERSION, CapabilityDomain, CapabilityRegistry,
};
use crate::json::{
    AgentJsonValueExt, JsonValue, f64_slice_json, obj_opt_str, obj_req, obj_req_f64_3, obj_req_f64_4, obj_req_str,
    obj_req_str_vec, parse_json, str_list_json, to_json_canonical, to_json_pretty,
};

// A duplicate field must not override an earlier policy flag or output destination.
// Preserve the foundation parser's normal depth and integer overflow rules.
fn parse_request_json(json: &str) -> Result<JsonValue, AgentError> {
    let options = foundation::json::JsonOptions {
        reject_duplicate_keys: true,
        ..Default::default()
    };
    foundation::json::parse_json_with_options(json, options)
        .map_err(|err| AgentError::SerializationError(err.0))
}

fn check_keys(map: &BTreeMap<String, JsonValue>, allowed: &[&str]) -> Result<(), AgentError> {
    if let Some(key) = map.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(AgentError::ValidationFailed(format!("unknown field '{key}'")));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FidelityMode {
    FaithfulReconstruction,
    GenerativeEnhancement,
}

impl FidelityMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FaithfulReconstruction => "faithful_reconstruction",
            Self::GenerativeEnhancement => "generative_enhancement",
        }
    }
}

impl FromStr for FidelityMode {
    type Err = AgentError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "faithful_reconstruction" | "faithful" => Ok(Self::FaithfulReconstruction),
            "generative_enhancement" | "generative" => Ok(Self::GenerativeEnhancement),
            other => Err(AgentError::ValidationFailed(format!(
                "unknown fidelity_mode '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LightKind {
    Directional,
    Point,
    Area,
    HdriEnvironment,
}

impl LightKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Directional => "directional",
            Self::Point => "point",
            Self::Area => "area",
            Self::HdriEnvironment => "hdri_environment",
        }
    }
}

impl FromStr for LightKind {
    type Err = AgentError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "directional" => Ok(Self::Directional),
            "point" => Ok(Self::Point),
            "area" => Ok(Self::Area),
            "hdri_environment" | "hdri" => Ok(Self::HdriEnvironment),
            other => Err(AgentError::ValidationFailed(format!(
                "unknown light_type '{other}'"
            ))),
        }
    }
}

/// Specification for controlled side-by-side / quantitative visual comparisons.
#[derive(Debug, Clone, PartialEq)]
pub struct ControlledComparisonSpec {
    pub comparison_id: String,
    pub reference_uri: String,
    pub candidate_uris: Vec<String>,
    pub metrics: Vec<String>,
    pub locked_seed: u64,
    pub locked_camera_id: Option<String>,
    pub roi_crop: Option<[u32; 4]>,
    pub fidelity_mode: FidelityMode,
    pub pass_thresholds: BTreeMap<String, f64>,
}

impl ControlledComparisonSpec {
    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "comparison_id".into(),
            JsonValue::String(self.comparison_id.clone()),
        );
        map.insert(
            "reference_uri".into(),
            JsonValue::String(self.reference_uri.clone()),
        );
        map.insert(
            "candidate_uris".into(),
            str_list_json(&self.candidate_uris),
        );
        map.insert("metrics".into(), str_list_json(&self.metrics));
        map.insert("locked_seed".into(), JsonValue::Int(self.locked_seed as i64));
        map.insert(
            "locked_camera_id".into(),
            self.locked_camera_id
                .as_ref()
                .map_or(JsonValue::Null, |s| JsonValue::String(s.clone())),
        );
        map.insert(
            "roi_crop".into(),
            match self.roi_crop {
                Some([x, y, w, h]) => JsonValue::Array(vec![
                    JsonValue::Int(i64::from(x)),
                    JsonValue::Int(i64::from(y)),
                    JsonValue::Int(i64::from(w)),
                    JsonValue::Int(i64::from(h)),
                ]),
                None => JsonValue::Null,
            },
        );
        map.insert(
            "fidelity_mode".into(),
            JsonValue::String(self.fidelity_mode.as_str().to_string()),
        );
        let mut thresh = BTreeMap::new();
        for (k, v) in &self.pass_thresholds {
            thresh.insert(k.clone(), JsonValue::Float(*v));
        }
        map.insert("pass_thresholds".into(), JsonValue::Object(thresh));
        JsonValue::Object(map)
    }

    pub fn from_json_value(val: &JsonValue) -> Result<Self, AgentError> {
        let map = val.req_object()?;
        check_keys(map, &[
            "comparison_id", "reference_uri", "candidate_uris", "metrics", "locked_seed",
            "locked_camera_id", "roi_crop", "fidelity_mode", "pass_thresholds",
        ])?;
        let roi_crop = match map.get("roi_crop") {
            None | Some(JsonValue::Null) => None,
            Some(v) => {
                let arr = v.req_array()?;
                if arr.len() != 4 {
                    return Err(AgentError::SerializationError(
                        "roi_crop must have 4 integer elements [x, y, w, h]".to_string(),
                    ));
                }
                Some([
                    arr[0].req_u32()?,
                    arr[1].req_u32()?,
                    arr[2].req_u32()?,
                    arr[3].req_u32()?,
                ])
            }
        };
        let mut pass_thresholds = BTreeMap::new();
        if let Some(t_val) = map.get("pass_thresholds") {
            for (k, v) in t_val.req_object()? {
                let f = v.req_f64()?;
                if !f.is_finite() {
                    return Err(AgentError::ValidationFailed(format!(
                        "pass_thresholds['{k}'] must be finite"
                    )));
                }
                pass_thresholds.insert(k.clone(), f);
            }
        }
        Ok(Self {
            comparison_id: obj_req_str(map, "comparison_id")?.to_string(),
            reference_uri: obj_req_str(map, "reference_uri")?.to_string(),
            candidate_uris: obj_req_str_vec(map, "candidate_uris")?,
            metrics: obj_req_str_vec(map, "metrics")?,
            locked_seed: obj_req(map, "locked_seed")?.req_u64()?,
            locked_camera_id: obj_opt_str(map, "locked_camera_id")?,
            roi_crop,
            fidelity_mode: obj_req_str(map, "fidelity_mode")?.parse()?,
            pass_thresholds,
        })
    }

    pub fn to_json(&self) -> Result<String, AgentError> {
        to_json_canonical(&self.to_json_value())
    }

    pub fn from_json(json: &str) -> Result<Self, AgentError> {
        Self::from_json_value(&parse_request_json(json)?)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum AgentOperation {
    InspectCapabilities {
        domain: Option<CapabilityDomain>,
    },
    ConfigureScene {
        entity_id: String,
        role: String,
        position: [f64; 3],
        scale: [f64; 3],
        rotation_deg: [f64; 3],
        visible: bool,
    },
    ConfigureMaterial {
        entity_id: String,
        material_name: String,
        base_color: [f64; 4],
        roughness: f64,
        metallic: f64,
        albedo_texture_uri: Option<String>,
    },
    ConfigureLighting {
        light_id: String,
        light_type: LightKind,
        direction_or_pos: [f64; 3],
        color_rgb: [f64; 3],
        intensity: f64,
        environment_hdri_uri: Option<String>,
    },
    InvokeRender {
        output_uri: String,
        width: u32,
        height: u32,
        samples_per_pixel: u32,
        aovs: Vec<String>,
        seed: u64,
    },
    InvokeEnhancement {
        input_uri: String,
        output_uri: String,
        scale_factor: u32,
        fidelity_mode: FidelityMode,
        algorithm: String,
        denoise: bool,
    },
    RunControlledComparison {
        spec: ControlledComparisonSpec,
    },
    QueryAssetDb {
        uri_prefix: Option<String>,
        kind: Option<String>,
        include_dependents_of: Option<String>,
    },
    InvokeBackend {
        capability_id: String,
        backend_id: Option<String>,
        action: String,
        params: BTreeMap<String, JsonValue>,
    },
}

impl AgentOperation {
    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        match self {
            Self::InspectCapabilities { domain } => {
                map.insert("kind".into(), JsonValue::String("inspect_capabilities".into()));
                map.insert(
                    "domain".into(),
                    domain.map_or(JsonValue::Null, |d| JsonValue::String(d.as_str().into())),
                );
            }
            Self::ConfigureScene {
                entity_id,
                role,
                position,
                scale,
                rotation_deg,
                visible,
            } => {
                map.insert("kind".into(), JsonValue::String("configure_scene".into()));
                map.insert("entity_id".into(), JsonValue::String(entity_id.clone()));
                map.insert("role".into(), JsonValue::String(role.clone()));
                map.insert("position".into(), f64_slice_json(position));
                map.insert("scale".into(), f64_slice_json(scale));
                map.insert("rotation_deg".into(), f64_slice_json(rotation_deg));
                map.insert("visible".into(), JsonValue::Bool(*visible));
            }
            Self::ConfigureMaterial {
                entity_id,
                material_name,
                base_color,
                roughness,
                metallic,
                albedo_texture_uri,
            } => {
                map.insert("kind".into(), JsonValue::String("configure_material".into()));
                map.insert("entity_id".into(), JsonValue::String(entity_id.clone()));
                map.insert(
                    "material_name".into(),
                    JsonValue::String(material_name.clone()),
                );
                map.insert("base_color".into(), f64_slice_json(base_color));
                map.insert("roughness".into(), JsonValue::Float(*roughness));
                map.insert("metallic".into(), JsonValue::Float(*metallic));
                map.insert(
                    "albedo_texture_uri".into(),
                    albedo_texture_uri
                        .as_ref()
                        .map_or(JsonValue::Null, |s| JsonValue::String(s.clone())),
                );
            }
            Self::ConfigureLighting {
                light_id,
                light_type,
                direction_or_pos,
                color_rgb,
                intensity,
                environment_hdri_uri,
            } => {
                map.insert("kind".into(), JsonValue::String("configure_lighting".into()));
                map.insert("light_id".into(), JsonValue::String(light_id.clone()));
                map.insert(
                    "light_type".into(),
                    JsonValue::String(light_type.as_str().into()),
                );
                map.insert("direction_or_pos".into(), f64_slice_json(direction_or_pos));
                map.insert("color_rgb".into(), f64_slice_json(color_rgb));
                map.insert("intensity".into(), JsonValue::Float(*intensity));
                map.insert(
                    "environment_hdri_uri".into(),
                    environment_hdri_uri
                        .as_ref()
                        .map_or(JsonValue::Null, |s| JsonValue::String(s.clone())),
                );
            }
            Self::InvokeRender {
                output_uri,
                width,
                height,
                samples_per_pixel,
                aovs,
                seed,
            } => {
                map.insert("kind".into(), JsonValue::String("invoke_render".into()));
                map.insert("output_uri".into(), JsonValue::String(output_uri.clone()));
                map.insert("width".into(), JsonValue::Int(i64::from(*width)));
                map.insert("height".into(), JsonValue::Int(i64::from(*height)));
                map.insert(
                    "samples_per_pixel".into(),
                    JsonValue::Int(i64::from(*samples_per_pixel)),
                );
                map.insert("aovs".into(), str_list_json(aovs));
                map.insert("seed".into(), JsonValue::Int(*seed as i64));
            }
            Self::InvokeEnhancement {
                input_uri,
                output_uri,
                scale_factor,
                fidelity_mode,
                algorithm,
                denoise,
            } => {
                map.insert("kind".into(), JsonValue::String("invoke_enhancement".into()));
                map.insert("input_uri".into(), JsonValue::String(input_uri.clone()));
                map.insert("output_uri".into(), JsonValue::String(output_uri.clone()));
                map.insert(
                    "scale_factor".into(),
                    JsonValue::Int(i64::from(*scale_factor)),
                );
                map.insert(
                    "fidelity_mode".into(),
                    JsonValue::String(fidelity_mode.as_str().into()),
                );
                map.insert("algorithm".into(), JsonValue::String(algorithm.clone()));
                map.insert("denoise".into(), JsonValue::Bool(*denoise));
            }
            Self::RunControlledComparison { spec } => {
                map.insert(
                    "kind".into(),
                    JsonValue::String("run_controlled_comparison".into()),
                );
                map.insert("spec".into(), spec.to_json_value());
            }
            Self::QueryAssetDb {
                uri_prefix,
                kind,
                include_dependents_of,
            } => {
                map.insert("kind".into(), JsonValue::String("query_asset_db".into()));
                map.insert(
                    "uri_prefix".into(),
                    uri_prefix
                        .as_ref()
                        .map_or(JsonValue::Null, |s| JsonValue::String(s.clone())),
                );
                map.insert(
                    "asset_kind".into(),
                    kind.as_ref()
                        .map_or(JsonValue::Null, |s| JsonValue::String(s.clone())),
                );
                map.insert(
                    "include_dependents_of".into(),
                    include_dependents_of
                        .as_ref()
                        .map_or(JsonValue::Null, |s| JsonValue::String(s.clone())),
                );
            }
            Self::InvokeBackend {
                capability_id,
                backend_id,
                action,
                params,
            } => {
                map.insert("kind".into(), JsonValue::String("invoke_backend".into()));
                map.insert(
                    "capability_id".into(),
                    JsonValue::String(capability_id.clone()),
                );
                map.insert(
                    "backend_id".into(),
                    backend_id
                        .as_ref()
                        .map_or(JsonValue::Null, |s| JsonValue::String(s.clone())),
                );
                map.insert("action".into(), JsonValue::String(action.clone()));
                map.insert("params".into(), JsonValue::Object(params.clone()));
            }
        }
        JsonValue::Object(map)
    }

    pub fn from_json_value(val: &JsonValue) -> Result<Self, AgentError> {
        let map = val.req_object()?;
        let kind = obj_req_str(map, "kind")?;
        // Only params and pass_thresholds are open maps. Their own contracts
        // perform validation after the target has been selected.
        let fields: &[&str] = match kind {
            "inspect_capabilities" => &["kind", "domain"],
            "configure_scene" => &["kind", "entity_id", "role", "position", "scale", "rotation_deg", "visible"],
            "configure_material" => &["kind", "entity_id", "material_name", "base_color", "roughness", "metallic", "albedo_texture_uri"],
            "configure_lighting" => &["kind", "light_id", "light_type", "direction_or_pos", "color_rgb", "intensity", "environment_hdri_uri"],
            "invoke_render" => &["kind", "output_uri", "width", "height", "samples_per_pixel", "aovs", "seed"],
            "invoke_enhancement" => &["kind", "input_uri", "output_uri", "scale_factor", "fidelity_mode", "algorithm", "denoise"],
            "run_controlled_comparison" => &["kind", "spec"],
            "query_asset_db" => &["kind", "uri_prefix", "asset_kind", "include_dependents_of"],
            "invoke_backend" => &["kind", "capability_id", "backend_id", "action", "params"],
            other => return Err(AgentError::UnsupportedCapability(format!("unknown operation kind '{other}'"))),
        };
        check_keys(map, fields)?;
        match kind {
            "inspect_capabilities" => {
                let domain = match obj_opt_str(map, "domain")? {
                    Some(s) => Some(s.parse()?),
                    None => None,
                };
                Ok(Self::InspectCapabilities { domain })
            }
            "configure_scene" => Ok(Self::ConfigureScene {
                entity_id: obj_req_str(map, "entity_id")?.to_string(),
                role: obj_opt_str(map, "role")?.unwrap_or_else(|| "geometry".to_string()),
                position: obj_req_f64_3(map, "position")?,
                scale: obj_req_f64_3(map, "scale")?,
                rotation_deg: obj_req_f64_3(map, "rotation_deg")?,
                visible: obj_req(map, "visible")?.req_bool()?,
            }),
            "configure_material" => Ok(Self::ConfigureMaterial {
                entity_id: obj_req_str(map, "entity_id")?.to_string(),
                material_name: obj_req_str(map, "material_name")?.to_string(),
                base_color: obj_req_f64_4(map, "base_color")?,
                roughness: obj_req(map, "roughness")?.req_f64()?,
                metallic: obj_req(map, "metallic")?.req_f64()?,
                albedo_texture_uri: obj_opt_str(map, "albedo_texture_uri")?,
            }),
            "configure_lighting" => Ok(Self::ConfigureLighting {
                light_id: obj_req_str(map, "light_id")?.to_string(),
                light_type: obj_req_str(map, "light_type")?.parse()?,
                direction_or_pos: obj_req_f64_3(map, "direction_or_pos")?,
                color_rgb: obj_req_f64_3(map, "color_rgb")?,
                intensity: obj_req(map, "intensity")?.req_f64()?,
                environment_hdri_uri: obj_opt_str(map, "environment_hdri_uri")?,
            }),
            "invoke_render" => Ok(Self::InvokeRender {
                output_uri: obj_req_str(map, "output_uri")?.to_string(),
                width: obj_req(map, "width")?.req_u32()?,
                height: obj_req(map, "height")?.req_u32()?,
                samples_per_pixel: obj_req(map, "samples_per_pixel")?.req_u32()?,
                aovs: obj_req_str_vec(map, "aovs")?,
                seed: obj_req(map, "seed")?.req_u64()?,
            }),
            "invoke_enhancement" => Ok(Self::InvokeEnhancement {
                input_uri: obj_req_str(map, "input_uri")?.to_string(),
                output_uri: obj_req_str(map, "output_uri")?.to_string(),
                scale_factor: obj_req(map, "scale_factor")?.req_u32()?,
                fidelity_mode: obj_req_str(map, "fidelity_mode")?.parse()?,
                algorithm: obj_req_str(map, "algorithm")?.to_string(),
                denoise: obj_req(map, "denoise")?.req_bool()?,
            }),
            "run_controlled_comparison" => Ok(Self::RunControlledComparison {
                spec: ControlledComparisonSpec::from_json_value(obj_req(map, "spec")?)?,
            }),
            "query_asset_db" => Ok(Self::QueryAssetDb {
                uri_prefix: obj_opt_str(map, "uri_prefix")?,
                kind: obj_opt_str(map, "asset_kind")?,
                include_dependents_of: obj_opt_str(map, "include_dependents_of")?,
            }),
            "invoke_backend" => {
                let params = match map.get("params") {
                    None | Some(JsonValue::Null) => BTreeMap::new(),
                    Some(v) => v.req_object()?.clone(),
                };
                Ok(Self::InvokeBackend {
                    capability_id: obj_req_str(map, "capability_id")?.to_string(),
                    backend_id: obj_opt_str(map, "backend_id")?,
                    action: obj_req_str(map, "action")?.to_string(),
                    params,
                })
            }
            other => Err(AgentError::UnsupportedCapability(format!(
                "unknown operation kind '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentRequest {
    pub schema_version: String,
    pub request_id: String,
    pub dry_run: bool,
    pub operation: AgentOperation,
}

impl AgentRequest {
    pub(crate) fn validate_id(id: &str) -> Result<(), AgentError> {
        if id.trim().is_empty() || id.contains('\0') {
            return Err(AgentError::ValidationFailed(
                "request_id must be nonblank and contain no NUL".into(),
            ));
        }
        Ok(())
    }

    pub fn new(request_id: impl Into<String>, operation: AgentOperation) -> Self {
        Self {
            schema_version: CAPABILITY_SCHEMA_VERSION.to_string(),
            request_id: request_id.into(),
            dry_run: false,
            operation,
        }
    }

    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "schema_version".into(),
            JsonValue::String(self.schema_version.clone()),
        );
        map.insert(
            "request_id".into(),
            JsonValue::String(self.request_id.clone()),
        );
        map.insert("dry_run".into(), JsonValue::Bool(self.dry_run));
        map.insert("operation".into(), self.operation.to_json_value());
        JsonValue::Object(map)
    }

    pub fn from_json_value(val: &JsonValue) -> Result<Self, AgentError> {
        let map = val.req_object()?;
        check_keys(map, &["schema_version", "request_id", "dry_run", "operation"])?;
        let schema_version = obj_req_str(map, "schema_version")?.to_string();
        let request_id = obj_req_str(map, "request_id")?.to_string();
        Self::validate_id(&request_id)?;
        let dry_run = match map.get("dry_run") {
            None => false,
            Some(v) => v.req_bool()?,
        };
        let operation = AgentOperation::from_json_value(obj_req(map, "operation")?)?;
        Ok(Self {
            schema_version,
            request_id,
            dry_run,
            operation,
        })
    }

    pub fn to_json(&self) -> Result<String, AgentError> {
        to_json_canonical(&self.to_json_value())
    }

    pub fn to_json_pretty(&self) -> Result<String, AgentError> {
        to_json_pretty(&self.to_json_value())
    }

    pub fn from_json(json: &str) -> Result<Self, AgentError> {
        Self::from_json_value(&parse_request_json(json)?)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseStatus {
    Ok,
    Error,
}

impl ResponseStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Error => "error",
        }
    }
}

impl FromStr for ResponseStatus {
    type Err = AgentError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "ok" => Ok(Self::Ok),
            "error" => Ok(Self::Error),
            other => Err(AgentError::SerializationError(format!(
                "unknown response status '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentErrorPayload {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

impl AgentErrorPayload {
    pub fn from_error(err: &AgentError) -> Self {
        Self {
            code: err.error_code().to_string(),
            message: err.to_string(),
            retryable: false,
        }
    }

    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("code".into(), JsonValue::String(self.code.clone()));
        map.insert("message".into(), JsonValue::String(self.message.clone()));
        map.insert("retryable".into(), JsonValue::Bool(self.retryable));
        JsonValue::Object(map)
    }

    pub fn from_json_value(val: &JsonValue) -> Result<Self, AgentError> {
        let map = val.req_object()?;
        Ok(Self {
            code: obj_req_str(map, "code")?.to_string(),
            message: obj_req_str(map, "message")?.to_string(),
            retryable: obj_req(map, "retryable")?.req_bool()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderMetrics {
    pub output_uri: String,
    pub width: u32,
    pub height: u32,
    pub samples_per_pixel: u32,
    pub seed: u64,
    pub aovs_generated: Vec<String>,
    pub output_sha256: String,
    pub byte_len: usize,
    pub is_software_fallback: bool,
    pub backend_label: String,
}

impl RenderMetrics {
    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("output_uri".into(), JsonValue::String(self.output_uri.clone()));
        map.insert("width".into(), JsonValue::Int(i64::from(self.width)));
        map.insert("height".into(), JsonValue::Int(i64::from(self.height)));
        map.insert(
            "samples_per_pixel".into(),
            JsonValue::Int(i64::from(self.samples_per_pixel)),
        );
        map.insert("seed".into(), JsonValue::Int(self.seed as i64));
        map.insert(
            "aovs_generated".into(),
            str_list_json(&self.aovs_generated),
        );
        map.insert(
            "output_sha256".into(),
            JsonValue::String(self.output_sha256.clone()),
        );
        map.insert("byte_len".into(), JsonValue::Int(self.byte_len as i64));
        map.insert(
            "is_software_fallback".into(),
            JsonValue::Bool(self.is_software_fallback),
        );
        map.insert(
            "backend_label".into(),
            JsonValue::String(self.backend_label.clone()),
        );
        JsonValue::Object(map)
    }

    pub fn from_json_value(val: &JsonValue) -> Result<Self, AgentError> {
        let map = val.req_object()?;
        let is_software_fallback = match map.get("is_software_fallback") {
            Some(v) => v.req_bool()?,
            None => false,
        };
        let backend_label = match map.get("backend_label") {
            Some(v) => v.req_str()?.to_string(),
            None => String::new(),
        };
        Ok(Self {
            output_uri: obj_req_str(map, "output_uri")?.to_string(),
            width: obj_req(map, "width")?.req_u32()?,
            height: obj_req(map, "height")?.req_u32()?,
            samples_per_pixel: obj_req(map, "samples_per_pixel")?.req_u32()?,
            seed: obj_req(map, "seed")?.req_u64()?,
            aovs_generated: obj_req_str_vec(map, "aovs_generated")?,
            output_sha256: obj_req_str(map, "output_sha256")?.to_string(),
            byte_len: obj_req(map, "byte_len")?.req_usize()?,
            is_software_fallback,
            backend_label,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnhancementMetrics {
    pub input_uri: String,
    pub output_uri: String,
    pub output_width: u32,
    pub output_height: u32,
    pub fidelity_mode: FidelityMode,
    pub algorithm: String,
    pub denoised: bool,
    pub output_sha256: String,
}

impl EnhancementMetrics {
    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("input_uri".into(), JsonValue::String(self.input_uri.clone()));
        map.insert("output_uri".into(), JsonValue::String(self.output_uri.clone()));
        map.insert(
            "output_width".into(),
            JsonValue::Int(i64::from(self.output_width)),
        );
        map.insert(
            "output_height".into(),
            JsonValue::Int(i64::from(self.output_height)),
        );
        map.insert(
            "fidelity_mode".into(),
            JsonValue::String(self.fidelity_mode.as_str().into()),
        );
        map.insert("algorithm".into(), JsonValue::String(self.algorithm.clone()));
        map.insert("denoised".into(), JsonValue::Bool(self.denoised));
        map.insert(
            "output_sha256".into(),
            JsonValue::String(self.output_sha256.clone()),
        );
        JsonValue::Object(map)
    }

    pub fn from_json_value(val: &JsonValue) -> Result<Self, AgentError> {
        let map = val.req_object()?;
        Ok(Self {
            input_uri: obj_req_str(map, "input_uri")?.to_string(),
            output_uri: obj_req_str(map, "output_uri")?.to_string(),
            output_width: obj_req(map, "output_width")?.req_u32()?,
            output_height: obj_req(map, "output_height")?.req_u32()?,
            fidelity_mode: obj_req_str(map, "fidelity_mode")?.parse()?,
            algorithm: obj_req_str(map, "algorithm")?.to_string(),
            denoised: obj_req(map, "denoised")?.req_bool()?,
            output_sha256: obj_req_str(map, "output_sha256")?.to_string(),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CandidateComparisonMetrics {
    pub candidate_uri: String,
    pub metrics: BTreeMap<String, f64>,
    pub passed: bool,
    pub failed_checks: Vec<String>,
}

impl CandidateComparisonMetrics {
    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "candidate_uri".into(),
            JsonValue::String(self.candidate_uri.clone()),
        );
        let mut m = BTreeMap::new();
        for (k, v) in &self.metrics {
            m.insert(k.clone(), JsonValue::Float(*v));
        }
        map.insert("metrics".into(), JsonValue::Object(m));
        map.insert("passed".into(), JsonValue::Bool(self.passed));
        map.insert("failed_checks".into(), str_list_json(&self.failed_checks));
        JsonValue::Object(map)
    }

    pub fn from_json_value(val: &JsonValue) -> Result<Self, AgentError> {
        let map = val.req_object()?;
        let mut metrics = BTreeMap::new();
        for (k, v) in obj_req(map, "metrics")?.req_object()? {
            let f = v.req_f64()?;
            if !f.is_finite() {
                return Err(AgentError::ValidationFailed(format!(
                    "metrics['{k}'] must be finite"
                )));
            }
            metrics.insert(k.clone(), f);
        }
        Ok(Self {
            candidate_uri: obj_req_str(map, "candidate_uri")?.to_string(),
            metrics,
            passed: obj_req(map, "passed")?.req_bool()?,
            failed_checks: obj_req_str_vec(map, "failed_checks")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ComparisonReport {
    pub comparison_id: String,
    pub reference_uri: String,
    pub locked_seed: u64,
    pub fidelity_mode: FidelityMode,
    pub candidates: Vec<CandidateComparisonMetrics>,
    pub all_passed: bool,
}

impl ComparisonReport {
    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "comparison_id".into(),
            JsonValue::String(self.comparison_id.clone()),
        );
        map.insert(
            "reference_uri".into(),
            JsonValue::String(self.reference_uri.clone()),
        );
        map.insert("locked_seed".into(), JsonValue::Int(self.locked_seed as i64));
        map.insert(
            "fidelity_mode".into(),
            JsonValue::String(self.fidelity_mode.as_str().into()),
        );
        map.insert(
            "candidates".into(),
            JsonValue::Array(
                self.candidates
                    .iter()
                    .map(CandidateComparisonMetrics::to_json_value)
                    .collect(),
            ),
        );
        map.insert("all_passed".into(), JsonValue::Bool(self.all_passed));
        JsonValue::Object(map)
    }

    pub fn from_json_value(val: &JsonValue) -> Result<Self, AgentError> {
        let map = val.req_object()?;
        let arr = obj_req(map, "candidates")?.req_array()?;
        let mut candidates = Vec::with_capacity(arr.len());
        for item in arr {
            candidates.push(CandidateComparisonMetrics::from_json_value(item)?);
        }
        Ok(Self {
            comparison_id: obj_req_str(map, "comparison_id")?.to_string(),
            reference_uri: obj_req_str(map, "reference_uri")?.to_string(),
            locked_seed: obj_req(map, "locked_seed")?.req_u64()?,
            fidelity_mode: obj_req_str(map, "fidelity_mode")?.parse()?,
            candidates,
            all_passed: obj_req(map, "all_passed")?.req_bool()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetSummary {
    pub id: u64,
    pub uri: String,
    pub kind: String,
    pub version: u64,
    pub byte_len: usize,
    pub sha256: String,
    pub dependents: Vec<String>,
}

impl AssetSummary {
    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("id".into(), JsonValue::Int(self.id as i64));
        map.insert("uri".into(), JsonValue::String(self.uri.clone()));
        map.insert("kind".into(), JsonValue::String(self.kind.clone()));
        map.insert("version".into(), JsonValue::Int(self.version as i64));
        map.insert("byte_len".into(), JsonValue::Int(self.byte_len as i64));
        map.insert("sha256".into(), JsonValue::String(self.sha256.clone()));
        map.insert("dependents".into(), str_list_json(&self.dependents));
        JsonValue::Object(map)
    }

    pub fn from_json_value(val: &JsonValue) -> Result<Self, AgentError> {
        let map = val.req_object()?;
        Ok(Self {
            id: obj_req(map, "id")?.req_u64()?,
            uri: obj_req_str(map, "uri")?.to_string(),
            kind: obj_req_str(map, "kind")?.to_string(),
            version: obj_req(map, "version")?.req_u64()?,
            byte_len: obj_req(map, "byte_len")?.req_usize()?,
            sha256: obj_req_str(map, "sha256")?.to_string(),
            dependents: obj_req_str_vec(map, "dependents")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetQueryReport {
    pub total_matched: usize,
    pub assets: Vec<AssetSummary>,
}

impl AssetQueryReport {
    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "total_matched".into(),
            JsonValue::Int(self.total_matched as i64),
        );
        map.insert(
            "assets".into(),
            JsonValue::Array(self.assets.iter().map(AssetSummary::to_json_value).collect()),
        );
        JsonValue::Object(map)
    }

    pub fn from_json_value(val: &JsonValue) -> Result<Self, AgentError> {
        let map = val.req_object()?;
        let arr = obj_req(map, "assets")?.req_array()?;
        let mut assets = Vec::with_capacity(arr.len());
        for item in arr {
            assets.push(AssetSummary::from_json_value(item)?);
        }
        Ok(Self {
            total_matched: obj_req(map, "total_matched")?.req_usize()?,
            assets,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BackendExecutionReport {
    pub capability_id: String,
    pub backend_id: String,
    pub provider: String,
    pub maturity: BackendMaturity,
    pub action: String,
    pub metrics: BTreeMap<String, f64>,
    pub details: BTreeMap<String, String>,
    pub output_uri: Option<String>,
    pub is_software_fallback: bool,
    pub backend_label: String,
}

impl BackendExecutionReport {
    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "capability_id".into(),
            JsonValue::String(self.capability_id.clone()),
        );
        map.insert(
            "backend_id".into(),
            JsonValue::String(self.backend_id.clone()),
        );
        map.insert("provider".into(), JsonValue::String(self.provider.clone()));
        map.insert(
            "maturity".into(),
            JsonValue::String(self.maturity.as_str().to_string()),
        );
        map.insert("action".into(), JsonValue::String(self.action.clone()));
        let mut metrics = BTreeMap::new();
        for (k, v) in &self.metrics {
            metrics.insert(k.clone(), JsonValue::Float(*v));
        }
        map.insert("metrics".into(), JsonValue::Object(metrics));
        let mut details = BTreeMap::new();
        for (k, v) in &self.details {
            details.insert(k.clone(), JsonValue::String(v.clone()));
        }
        map.insert("details".into(), JsonValue::Object(details));
        map.insert(
            "output_uri".into(),
            self.output_uri
                .as_ref()
                .map_or(JsonValue::Null, |s| JsonValue::String(s.clone())),
        );
        map.insert(
            "is_software_fallback".into(),
            JsonValue::Bool(self.is_software_fallback),
        );
        map.insert(
            "backend_label".into(),
            JsonValue::String(self.backend_label.clone()),
        );
        JsonValue::Object(map)
    }

    pub fn from_json_value(val: &JsonValue) -> Result<Self, AgentError> {
        let map = val.req_object()?;
        let mut metrics = BTreeMap::new();
        for (k, v) in obj_req(map, "metrics")?.req_object()? {
            let f = v.req_f64()?;
            if !f.is_finite() {
                return Err(AgentError::ValidationFailed(format!(
                    "metrics['{k}'] must be finite"
                )));
            }
            metrics.insert(k.clone(), f);
        }
        let mut details = BTreeMap::new();
        for (k, v) in obj_req(map, "details")?.req_object()? {
            details.insert(k.clone(), v.req_str()?.to_string());
        }
        let provider = obj_req_str(map, "provider")?.to_string();
        let is_software_fallback = match map.get("is_software_fallback") {
            Some(v) => v.req_bool()?,
            None => false,
        };
        let backend_label = match map.get("backend_label") {
            Some(v) => v.req_str()?.to_string(),
            None => provider.clone(),
        };
        Ok(Self {
            capability_id: obj_req_str(map, "capability_id")?.to_string(),
            backend_id: obj_req_str(map, "backend_id")?.to_string(),
            provider,
            maturity: obj_req_str(map, "maturity")?.parse()?,
            action: obj_req_str(map, "action")?.to_string(),
            metrics,
            details,
            output_uri: obj_opt_str(map, "output_uri")?,
            is_software_fallback,
            backend_label,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ResponsePayload {
    Capabilities(CapabilityRegistry),
    SceneConfigured {
        entity_id: String,
        asset_id: u64,
        version: u64,
    },
    MaterialConfigured {
        entity_id: String,
        material_name: String,
        asset_id: u64,
    },
    LightingConfigured {
        light_id: String,
        light_type: LightKind,
        asset_id: u64,
    },
    RenderCompleted(RenderMetrics),
    EnhancementCompleted(EnhancementMetrics),
    ComparisonCompleted(ComparisonReport),
    AssetQueryCompleted(AssetQueryReport),
    BackendCompleted(BackendExecutionReport),
}

impl ResponsePayload {
    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        match self {
            Self::Capabilities(reg) => {
                map.insert("kind".into(), JsonValue::String("capabilities".into()));
                map.insert("registry".into(), reg.to_json_value());
            }
            Self::SceneConfigured {
                entity_id,
                asset_id,
                version,
            } => {
                map.insert("kind".into(), JsonValue::String("scene_configured".into()));
                map.insert("entity_id".into(), JsonValue::String(entity_id.clone()));
                map.insert("asset_id".into(), JsonValue::Int(*asset_id as i64));
                map.insert("version".into(), JsonValue::Int(*version as i64));
            }
            Self::MaterialConfigured {
                entity_id,
                material_name,
                asset_id,
            } => {
                map.insert(
                    "kind".into(),
                    JsonValue::String("material_configured".into()),
                );
                map.insert("entity_id".into(), JsonValue::String(entity_id.clone()));
                map.insert(
                    "material_name".into(),
                    JsonValue::String(material_name.clone()),
                );
                map.insert("asset_id".into(), JsonValue::Int(*asset_id as i64));
            }
            Self::LightingConfigured {
                light_id,
                light_type,
                asset_id,
            } => {
                map.insert(
                    "kind".into(),
                    JsonValue::String("lighting_configured".into()),
                );
                map.insert("light_id".into(), JsonValue::String(light_id.clone()));
                map.insert(
                    "light_type".into(),
                    JsonValue::String(light_type.as_str().into()),
                );
                map.insert("asset_id".into(), JsonValue::Int(*asset_id as i64));
            }
            Self::RenderCompleted(m) => {
                map.insert("kind".into(), JsonValue::String("render_completed".into()));
                map.insert("metrics".into(), m.to_json_value());
            }
            Self::EnhancementCompleted(m) => {
                map.insert(
                    "kind".into(),
                    JsonValue::String("enhancement_completed".into()),
                );
                map.insert("metrics".into(), m.to_json_value());
            }
            Self::ComparisonCompleted(r) => {
                map.insert(
                    "kind".into(),
                    JsonValue::String("comparison_completed".into()),
                );
                map.insert("report".into(), r.to_json_value());
            }
            Self::AssetQueryCompleted(q) => {
                map.insert(
                    "kind".into(),
                    JsonValue::String("asset_query_completed".into()),
                );
                map.insert("report".into(), q.to_json_value());
            }
            Self::BackendCompleted(b) => {
                map.insert("kind".into(), JsonValue::String("backend_completed".into()));
                map.insert("report".into(), b.to_json_value());
            }
        }
        JsonValue::Object(map)
    }

    pub fn from_json_value(val: &JsonValue) -> Result<Self, AgentError> {
        let map = val.req_object()?;
        match obj_req_str(map, "kind")? {
            "capabilities" => Ok(Self::Capabilities(CapabilityRegistry::from_json_value(
                obj_req(map, "registry")?,
            )?)),
            "scene_configured" => Ok(Self::SceneConfigured {
                entity_id: obj_req_str(map, "entity_id")?.to_string(),
                asset_id: obj_req(map, "asset_id")?.req_u64()?,
                version: obj_req(map, "version")?.req_u64()?,
            }),
            "material_configured" => Ok(Self::MaterialConfigured {
                entity_id: obj_req_str(map, "entity_id")?.to_string(),
                material_name: obj_req_str(map, "material_name")?.to_string(),
                asset_id: obj_req(map, "asset_id")?.req_u64()?,
            }),
            "lighting_configured" => Ok(Self::LightingConfigured {
                light_id: obj_req_str(map, "light_id")?.to_string(),
                light_type: obj_req_str(map, "light_type")?.parse()?,
                asset_id: obj_req(map, "asset_id")?.req_u64()?,
            }),
            "render_completed" => Ok(Self::RenderCompleted(RenderMetrics::from_json_value(
                obj_req(map, "metrics")?,
            )?)),
            "enhancement_completed" => Ok(Self::EnhancementCompleted(
                EnhancementMetrics::from_json_value(obj_req(map, "metrics")?)?,
            )),
            "comparison_completed" => Ok(Self::ComparisonCompleted(
                ComparisonReport::from_json_value(obj_req(map, "report")?)?,
            )),
            "asset_query_completed" => Ok(Self::AssetQueryCompleted(
                AssetQueryReport::from_json_value(obj_req(map, "report")?)?,
            )),
            "backend_completed" => Ok(Self::BackendCompleted(
                BackendExecutionReport::from_json_value(obj_req(map, "report")?)?,
            )),
            other => Err(AgentError::SerializationError(format!(
                "unknown response payload kind '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentResponse {
    pub schema_version: String,
    pub request_id: String,
    pub status: ResponseStatus,
    pub payload: Option<ResponsePayload>,
    pub error: Option<AgentErrorPayload>,
}

impl AgentResponse {
    pub fn ok(request_id: impl Into<String>, payload: ResponsePayload) -> Self {
        Self {
            schema_version: CAPABILITY_SCHEMA_VERSION.to_string(),
            request_id: request_id.into(),
            status: ResponseStatus::Ok,
            payload: Some(payload),
            error: None,
        }
    }

    pub fn err(request_id: impl Into<String>, error: &AgentError) -> Self {
        Self {
            schema_version: CAPABILITY_SCHEMA_VERSION.to_string(),
            request_id: request_id.into(),
            status: ResponseStatus::Error,
            payload: None,
            error: Some(AgentErrorPayload::from_error(error)),
        }
    }

    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "schema_version".into(),
            JsonValue::String(self.schema_version.clone()),
        );
        map.insert(
            "request_id".into(),
            JsonValue::String(self.request_id.clone()),
        );
        map.insert(
            "status".into(),
            JsonValue::String(self.status.as_str().into()),
        );
        map.insert(
            "payload".into(),
            self.payload
                .as_ref()
                .map_or(JsonValue::Null, ResponsePayload::to_json_value),
        );
        map.insert(
            "error".into(),
            self.error
                .as_ref()
                .map_or(JsonValue::Null, AgentErrorPayload::to_json_value),
        );
        JsonValue::Object(map)
    }

    pub fn from_json_value(val: &JsonValue) -> Result<Self, AgentError> {
        let map = val.req_object()?;
        let payload = match map.get("payload") {
            None | Some(JsonValue::Null) => None,
            Some(v) => Some(ResponsePayload::from_json_value(v)?),
        };
        let error = match map.get("error") {
            None | Some(JsonValue::Null) => None,
            Some(v) => Some(AgentErrorPayload::from_json_value(v)?),
        };
        Ok(Self {
            schema_version: obj_req_str(map, "schema_version")?.to_string(),
            request_id: obj_req_str(map, "request_id")?.to_string(),
            status: obj_req_str(map, "status")?.parse()?,
            payload,
            error,
        })
    }

    pub fn to_json(&self) -> Result<String, AgentError> {
        to_json_canonical(&self.to_json_value())
    }

    pub fn to_json_pretty(&self) -> Result<String, AgentError> {
        to_json_pretty(&self.to_json_value())
    }

    pub fn from_json(json: &str) -> Result<Self, AgentError> {
        Self::from_json_value(&parse_json(json)?)
    }
}
