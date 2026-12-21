//! Provider profile configuration schema, strict JSON/env loader, and registry builder.
//!
//! Configuration files are parsed strictly with [`crate::parse_json`], reject unknown fields
//! and secret/API-key fields, enforce regular-file and size limits on disk, and construct
//! existing [`crate::asset_gen`] providers/adapters without spawning processes or opening
//! network connections at load time.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use crate::json::{AgentJsonValueExt, JsonValue, parse_json, to_json_canonical, to_json_pretty};

use super::adapters::http::HttpUrl;
use super::adapters::{
    ComfyUiAdapter, ComfyUiConfig, DiffusersAdapter, DiffusersConfig, DiffusersTransport,
    OnnxTrtAdapter, OnnxTrtConfig, OnnxTrtTransport,
};
use super::provider::{
    AssetGenProvider, DeterministicMockProvider, MockProviderConfig, OFFLINE_PROVIDER_ID,
    OfflineFallbackProvider,
};
use super::registry::{AssetGenRegistry, FallbackPolicy};
use super::types::{
    AssetGenCapabilities, AssetGenError, AssetGenHealth, AssetGenHealthState, AssetGenJobId,
    AssetGenJobStatus, AssetGenOperation, AssetGenProviderInfo, AssetGenResponse, EditImageRequest,
    GenerateImageRequest, ImageTo3dRequest, RemoveBgRequest,
};

/// Current supported `schema` version for [`AssetGenConfig`].
pub const ASSET_GEN_CONFIG_SCHEMA: u32 = 1;

/// Maximum allowed configuration file / payload size in bytes (256 KiB).
pub const MAX_CONFIG_FILE_BYTES: u64 = 256 * 1024;

/// Environment variable naming a path to an [`AssetGenConfig`] JSON file.
pub const ENV_ASSET_GEN_CONFIG: &str = "FORGE_ASSET_GEN_CONFIG";

/// Optional environment variable overriding [`AssetGenConfig::active`].
pub const ENV_ASSET_GEN_PROVIDER: &str = "FORGE_ASSET_GEN_PROVIDER";

const TOP_LEVEL_FIELDS: &[&str] = &["schema", "active", "fallback", "providers"];
const PROFILE_FIELDS: &[&str] = &[
    "id",
    "display_name",
    "kind",
    "endpoint",
    "program",
    "args",
    "work_dir",
    "timeout_ms",
    "workflow_templates",
];

const FORBIDDEN_SECRET_SUBSTRINGS: &[&str] = &[
    "apikey",
    "token",
    "secret",
    "password",
    "passwd",
    "passphrase",
    "authorization",
    "bearer",
    "privatekey",
    "credential",
];

/// Supported provider backend kinds in [`ProviderProfile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ProfileKind {
    Offline,
    Mock,
    DiffusersHttp,
    DiffusersSubprocess,
    OnnxTrtCli,
    OnnxTrtHttp,
    ComfyUi,
}

impl ProfileKind {
    /// Every supported profile kind in declaration order.
    pub const ALL: [Self; 7] = [
        Self::Offline,
        Self::Mock,
        Self::DiffusersHttp,
        Self::DiffusersSubprocess,
        Self::OnnxTrtCli,
        Self::OnnxTrtHttp,
        Self::ComfyUi,
    ];

    /// Canonical snake_case JSON representation of this profile kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Offline => "offline",
            Self::Mock => "mock",
            Self::DiffusersHttp => "diffusers_http",
            Self::DiffusersSubprocess => "diffusers_subprocess",
            Self::OnnxTrtCli => "onnx_trt_cli",
            Self::OnnxTrtHttp => "onnx_trt_http",
            Self::ComfyUi => "comfyui",
        }
    }

    /// Parses the canonical snake_case profile kind name (inverse of [`Self::as_str`]).
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == name)
    }
}

impl fmt::Display for ProfileKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ProfileKind {
    type Err = AssetGenError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_name(s).ok_or_else(|| {
            AssetGenError::invalid_request(format!(
                "unknown provider profile kind '{s}'; expected one of: offline, mock, \
                 diffusers_http, diffusers_subprocess, onnx_trt_cli, onnx_trt_http, comfyui"
            ))
        })
    }
}

/// Returns the canonical JSON string name for a [`FallbackPolicy`].
#[must_use]
pub const fn fallback_policy_as_str(policy: FallbackPolicy) -> &'static str {
    match policy {
        FallbackPolicy::Strict => "strict",
        FallbackPolicy::FallbackToOffline => "fallback_to_offline",
        FallbackPolicy::FallbackToFirstHealthy => "fallback_to_first_healthy",
    }
}

/// Parses a canonical JSON string into a [`FallbackPolicy`].
pub fn parse_fallback_policy(name: &str) -> Result<FallbackPolicy, AssetGenError> {
    match name {
        "strict" => Ok(FallbackPolicy::Strict),
        "fallback_to_offline" => Ok(FallbackPolicy::FallbackToOffline),
        "fallback_to_first_healthy" => Ok(FallbackPolicy::FallbackToFirstHealthy),
        other => Err(AssetGenError::invalid_request(format!(
            "unknown fallback policy '{other}'; expected one of: strict, fallback_to_offline, \
             fallback_to_first_healthy"
        ))),
    }
}

/// Declarative configuration for a single asset-generation provider backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderProfile {
    /// Unique non-empty provider identifier registered in [`AssetGenRegistry`].
    pub id: String,
    /// Human-readable display name.
    pub display_name: String,
    /// Adapter/provider implementation kind.
    pub kind: ProfileKind,
    /// Base `http://` endpoint URL for HTTP-backed adapters.
    pub endpoint: Option<String>,
    /// Executable name or path for CLI/subprocess adapters.
    pub program: Option<String>,
    /// Arguments passed to `program` for CLI/subprocess adapters.
    pub args: Vec<String>,
    /// Optional working directory for `onnx_trt_cli` artifact confinement.
    pub work_dir: Option<PathBuf>,
    /// Optional per-operation timeout in milliseconds (must be `> 0` when set).
    pub timeout_ms: Option<u64>,
    /// Workflow JSON templates keyed by canonical operation name (`generate_image`,
    /// `edit_image`, `image_to_3d`, `remove_bg`) for `comfyui` profiles.
    pub workflow_templates: BTreeMap<String, String>,
}

impl ProviderProfile {
    /// Creates an [`ProfileKind::Offline`] profile.
    #[must_use]
    pub fn offline(id: impl Into<String>, display_name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            display_name: display_name.into(),
            kind: ProfileKind::Offline,
            endpoint: None,
            program: None,
            args: Vec::new(),
            work_dir: None,
            timeout_ms: None,
            workflow_templates: BTreeMap::new(),
        }
    }

    /// Creates a [`ProfileKind::Mock`] profile.
    #[must_use]
    pub fn mock(id: impl Into<String>, display_name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            display_name: display_name.into(),
            kind: ProfileKind::Mock,
            endpoint: None,
            program: None,
            args: Vec::new(),
            work_dir: None,
            timeout_ms: None,
            workflow_templates: BTreeMap::new(),
        }
    }

    /// Creates a [`ProfileKind::DiffusersHttp`] profile.
    #[must_use]
    pub fn diffusers_http(
        id: impl Into<String>,
        display_name: impl Into<String>,
        endpoint: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            display_name: display_name.into(),
            kind: ProfileKind::DiffusersHttp,
            endpoint: Some(endpoint.into()),
            program: None,
            args: Vec::new(),
            work_dir: None,
            timeout_ms: None,
            workflow_templates: BTreeMap::new(),
        }
    }

    /// Creates a [`ProfileKind::DiffusersSubprocess`] profile.
    #[must_use]
    pub fn diffusers_subprocess(
        id: impl Into<String>,
        display_name: impl Into<String>,
        program: impl Into<String>,
        args: Vec<String>,
    ) -> Self {
        Self {
            id: id.into(),
            display_name: display_name.into(),
            kind: ProfileKind::DiffusersSubprocess,
            endpoint: None,
            program: Some(program.into()),
            args,
            work_dir: None,
            timeout_ms: None,
            workflow_templates: BTreeMap::new(),
        }
    }

    /// Creates an [`ProfileKind::OnnxTrtCli`] profile.
    #[must_use]
    pub fn onnx_trt_cli(
        id: impl Into<String>,
        display_name: impl Into<String>,
        program: impl Into<String>,
        args: Vec<String>,
        work_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            id: id.into(),
            display_name: display_name.into(),
            kind: ProfileKind::OnnxTrtCli,
            endpoint: None,
            program: Some(program.into()),
            args,
            work_dir,
            timeout_ms: None,
            workflow_templates: BTreeMap::new(),
        }
    }

    /// Creates an [`ProfileKind::OnnxTrtHttp`] profile.
    #[must_use]
    pub fn onnx_trt_http(
        id: impl Into<String>,
        display_name: impl Into<String>,
        endpoint: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            display_name: display_name.into(),
            kind: ProfileKind::OnnxTrtHttp,
            endpoint: Some(endpoint.into()),
            program: None,
            args: Vec::new(),
            work_dir: None,
            timeout_ms: None,
            workflow_templates: BTreeMap::new(),
        }
    }

    /// Creates a [`ProfileKind::ComfyUi`] profile.
    #[must_use]
    pub fn comfyui(
        id: impl Into<String>,
        display_name: impl Into<String>,
        endpoint: impl Into<String>,
        workflow_templates: BTreeMap<String, String>,
    ) -> Self {
        Self {
            id: id.into(),
            display_name: display_name.into(),
            kind: ProfileKind::ComfyUi,
            endpoint: Some(endpoint.into()),
            program: None,
            args: Vec::new(),
            work_dir: None,
            timeout_ms: None,
            workflow_templates,
        }
    }

    /// Validates all profile fields, transport requirements, URL syntax, and template keys.
    pub fn validate(&self) -> Result<(), AssetGenError> {
        validate_provider_id(&self.id)?;

        if self.display_name.trim().is_empty()
            || self.display_name.chars().any(char::is_control)
        {
            return Err(AssetGenError::invalid_request(format!(
                "provider '{}' display_name must be non-blank without control characters",
                self.id
            )));
        }

        if self.timeout_ms == Some(0) {
            return Err(AssetGenError::invalid_request(format!(
                "provider '{}' timeout_ms must be greater than zero",
                self.id
            )));
        }

        for (idx, arg) in self.args.iter().enumerate() {
            if arg.contains('\0') {
                return Err(AssetGenError::invalid_request(format!(
                    "provider '{}' args[{idx}] must not contain NUL bytes",
                    self.id
                )));
            }
        }

        if let Some(work_dir) = &self.work_dir {
            validate_work_dir(&self.id, work_dir)?;
        }

        if let Some(program) = &self.program {
            validate_program(&self.id, program)?;
        }

        if let Some(endpoint) = &self.endpoint {
            HttpUrl::parse(endpoint, Some(&self.id))?;
        }

        for (op_name, template) in &self.workflow_templates {
            parse_operation_name(op_name)?;
            if template.trim().is_empty() || template.contains('\0') {
                return Err(AssetGenError::invalid_request(format!(
                    "provider '{}' workflow_templates['{op_name}'] must be non-blank without NUL bytes",
                    self.id
                )));
            }
        }

        match self.kind {
            ProfileKind::Offline | ProfileKind::Mock => {
                reject_unused_field(&self.id, self.kind, "endpoint", self.endpoint.is_some())?;
                reject_unused_field(&self.id, self.kind, "program", self.program.is_some())?;
                reject_unused_field(&self.id, self.kind, "args", !self.args.is_empty())?;
                reject_unused_field(&self.id, self.kind, "work_dir", self.work_dir.is_some())?;
                reject_unused_field(
                    &self.id,
                    self.kind,
                    "workflow_templates",
                    !self.workflow_templates.is_empty(),
                )?;
            }
            ProfileKind::DiffusersHttp | ProfileKind::OnnxTrtHttp => {
                if self.endpoint.is_none() {
                    return Err(AssetGenError::invalid_request(format!(
                        "provider '{}' (kind={}) requires an 'endpoint' http:// URL",
                        self.id, self.kind
                    )));
                }
                reject_unused_field(&self.id, self.kind, "program", self.program.is_some())?;
                reject_unused_field(&self.id, self.kind, "args", !self.args.is_empty())?;
                reject_unused_field(&self.id, self.kind, "work_dir", self.work_dir.is_some())?;
                reject_unused_field(
                    &self.id,
                    self.kind,
                    "workflow_templates",
                    !self.workflow_templates.is_empty(),
                )?;
            }
            ProfileKind::DiffusersSubprocess => {
                if self.program.is_none() {
                    return Err(AssetGenError::invalid_request(format!(
                        "provider '{}' (kind={}) requires a 'program' executable",
                        self.id, self.kind
                    )));
                }
                reject_unused_field(&self.id, self.kind, "endpoint", self.endpoint.is_some())?;
                reject_unused_field(&self.id, self.kind, "work_dir", self.work_dir.is_some())?;
                reject_unused_field(
                    &self.id,
                    self.kind,
                    "workflow_templates",
                    !self.workflow_templates.is_empty(),
                )?;
            }
            ProfileKind::OnnxTrtCli => {
                if self.program.is_none() {
                    return Err(AssetGenError::invalid_request(format!(
                        "provider '{}' (kind={}) requires a 'program' executable",
                        self.id, self.kind
                    )));
                }
                reject_unused_field(&self.id, self.kind, "endpoint", self.endpoint.is_some())?;
                reject_unused_field(
                    &self.id,
                    self.kind,
                    "workflow_templates",
                    !self.workflow_templates.is_empty(),
                )?;
            }
            ProfileKind::ComfyUi => {
                if self.endpoint.is_none() {
                    return Err(AssetGenError::invalid_request(format!(
                        "provider '{}' (kind={}) requires an 'endpoint' http:// URL",
                        self.id, self.kind
                    )));
                }
                reject_unused_field(&self.id, self.kind, "program", self.program.is_some())?;
                reject_unused_field(&self.id, self.kind, "args", !self.args.is_empty())?;
                reject_unused_field(&self.id, self.kind, "work_dir", self.work_dir.is_some())?;
            }
        }

        Ok(())
    }

    /// Converts this profile into a [`JsonValue`] object.
    pub fn to_json_value(&self) -> Result<JsonValue, AssetGenError> {
        let mut map = BTreeMap::new();
        map.insert("id".to_owned(), JsonValue::String(self.id.clone()));
        map.insert(
            "display_name".to_owned(),
            JsonValue::String(self.display_name.clone()),
        );
        map.insert(
            "kind".to_owned(),
            JsonValue::String(self.kind.as_str().to_owned()),
        );
        if let Some(endpoint) = &self.endpoint {
            map.insert("endpoint".to_owned(), JsonValue::String(endpoint.clone()));
        }
        if let Some(program) = &self.program {
            map.insert("program".to_owned(), JsonValue::String(program.clone()));
        }
        if !self.args.is_empty() {
            map.insert(
                "args".to_owned(),
                JsonValue::Array(self.args.iter().cloned().map(JsonValue::String).collect()),
            );
        }
        if let Some(work_dir) = &self.work_dir {
            let dir_str = work_dir.to_str().ok_or_else(|| {
                AssetGenError::invalid_request(format!(
                    "provider '{}' work_dir is not valid UTF-8",
                    self.id
                ))
            })?;
            map.insert("work_dir".to_owned(), JsonValue::String(dir_str.to_owned()));
        }
        if let Some(timeout_ms) = self.timeout_ms {
            let timeout_i64 = i64::try_from(timeout_ms).map_err(|_| {
                AssetGenError::invalid_request(format!(
                    "provider '{}' timeout_ms ({timeout_ms}) exceeds JSON i64 range",
                    self.id
                ))
            })?;
            map.insert("timeout_ms".to_owned(), JsonValue::Int(timeout_i64));
        }
        if !self.workflow_templates.is_empty() {
            let mut templates = BTreeMap::new();
            for (op, tmpl) in &self.workflow_templates {
                templates.insert(op.clone(), JsonValue::String(tmpl.clone()));
            }
            map.insert("workflow_templates".to_owned(), JsonValue::Object(templates));
        }
        Ok(JsonValue::Object(map))
    }

    fn from_json_value(val: &JsonValue, idx: usize) -> Result<Self, AssetGenError> {
        let obj = val.req_object().map_err(|e| {
            AssetGenError::invalid_request(format!("providers[{idx}] must be a JSON object: {e}"))
        })?;

        for key in obj.keys() {
            if !PROFILE_FIELDS.contains(&key.as_str()) {
                return Err(AssetGenError::invalid_request(format!(
                    "unknown field '{key}' in providers[{idx}]"
                )));
            }
        }

        let id = req_str_field(obj, "id", &format!("providers[{idx}]"))?.to_owned();
        let kind_str = req_str_field(obj, "kind", &format!("providers[{idx}]"))?;
        let kind = ProfileKind::from_str(kind_str)?;

        let display_name = match obj.get("display_name") {
            None => id.clone(),
            Some(v) => v
                .req_str()
                .map_err(|e| {
                    AssetGenError::invalid_request(format!(
                        "providers[{idx}].display_name must be a string: {e}"
                    ))
                })?
                .to_owned(),
        };

        let endpoint = opt_str_field(obj, "endpoint", &format!("providers[{idx}]"))?;
        let program = opt_str_field(obj, "program", &format!("providers[{idx}]"))?;
        let args = opt_str_vec_field(obj, "args", &format!("providers[{idx}]"))?;
        let work_dir =
            opt_str_field(obj, "work_dir", &format!("providers[{idx}]"))?.map(PathBuf::from);
        let timeout_ms = opt_u64_field(obj, "timeout_ms", &format!("providers[{idx}]"))?;
        let workflow_templates =
            opt_str_map_field(obj, "workflow_templates", &format!("providers[{idx}]"))?;

        let profile = Self {
            id,
            display_name,
            kind,
            endpoint,
            program,
            args,
            work_dir,
            timeout_ms,
            workflow_templates,
        };
        profile.validate()?;
        Ok(profile)
    }

    fn build_provider(&self) -> Result<Box<dyn AssetGenProvider>, AssetGenError> {
        self.validate()?;
        match self.kind {
            ProfileKind::Offline => {
                if self.id == OFFLINE_PROVIDER_ID && self.display_name == "Offline Fallback" {
                    Ok(Box::new(OfflineFallbackProvider::new()))
                } else {
                    Ok(Box::new(NamedOfflineProvider {
                        id: self.id.clone(),
                        display_name: self.display_name.clone(),
                    }))
                }
            }
            ProfileKind::Mock => {
                let cfg = MockProviderConfig {
                    provider_id: self.id.clone(),
                    display_name: self.display_name.clone(),
                    ..MockProviderConfig::default()
                };
                Ok(Box::new(DeterministicMockProvider::new(cfg)))
            }
            ProfileKind::DiffusersHttp => {
                let endpoint = self.endpoint.clone().ok_or_else(|| {
                    AssetGenError::invalid_request(format!(
                        "provider '{}' missing endpoint",
                        self.id
                    ))
                })?;
                let mut cfg = DiffusersConfig::http(self.id.clone(), endpoint);
                cfg.display_name = self.display_name.clone();
                if let Some(timeout_ms) = self.timeout_ms
                    && let DiffusersTransport::Http {
                        timeout_ms: target, ..
                    } = &mut cfg.transport
                {
                    *target = timeout_ms;
                }
                Ok(Box::new(DiffusersAdapter::new(cfg)))
            }
            ProfileKind::DiffusersSubprocess => {
                let program = self.program.clone().ok_or_else(|| {
                    AssetGenError::invalid_request(format!(
                        "provider '{}' missing program",
                        self.id
                    ))
                })?;
                let mut cfg =
                    DiffusersConfig::subprocess(self.id.clone(), program, self.args.clone());
                cfg.display_name = self.display_name.clone();
                if let Some(timeout_ms) = self.timeout_ms
                    && let DiffusersTransport::Subprocess {
                        timeout_ms: target, ..
                    } = &mut cfg.transport
                {
                    *target = timeout_ms;
                }
                Ok(Box::new(DiffusersAdapter::new(cfg)))
            }
            ProfileKind::OnnxTrtCli => {
                let program = self.program.clone().ok_or_else(|| {
                    AssetGenError::invalid_request(format!(
                        "provider '{}' missing program",
                        self.id
                    ))
                })?;
                let mut cfg = OnnxTrtConfig::cli(self.id.clone(), program, self.args.clone());
                cfg.display_name = self.display_name.clone();
                if let OnnxTrtTransport::Cli {
                    work_dir,
                    timeout_ms,
                    ..
                } = &mut cfg.transport
                {
                    *work_dir = self.work_dir.clone();
                    if let Some(t) = self.timeout_ms {
                        *timeout_ms = t;
                    }
                }
                Ok(Box::new(OnnxTrtAdapter::new(cfg)))
            }
            ProfileKind::OnnxTrtHttp => {
                let endpoint = self.endpoint.clone().ok_or_else(|| {
                    AssetGenError::invalid_request(format!(
                        "provider '{}' missing endpoint",
                        self.id
                    ))
                })?;
                let mut cfg = OnnxTrtConfig::http(self.id.clone(), endpoint);
                cfg.display_name = self.display_name.clone();
                if let Some(t) = self.timeout_ms
                    && let OnnxTrtTransport::Http { timeout_ms, .. } = &mut cfg.transport
                {
                    *timeout_ms = t;
                }
                Ok(Box::new(OnnxTrtAdapter::new(cfg)))
            }
            ProfileKind::ComfyUi => {
                let endpoint = self.endpoint.clone().ok_or_else(|| {
                    AssetGenError::invalid_request(format!(
                        "provider '{}' missing endpoint",
                        self.id
                    ))
                })?;
                let mut cfg = ComfyUiConfig::new(self.id.clone(), endpoint);
                cfg.display_name = self.display_name.clone();
                if let Some(t) = self.timeout_ms {
                    cfg.timeout_ms = t;
                }
                let mut parsed_templates = BTreeMap::new();
                for (op_name, template) in &self.workflow_templates {
                    let op = parse_operation_name(op_name)?;
                    parsed_templates.insert(op, template.clone());
                }
                cfg.workflow_templates = parsed_templates;
                Ok(Box::new(ComfyUiAdapter::new(cfg)))
            }
        }
    }
}

/// Top-level asset-generation provider registry configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetGenConfig {
    /// Configuration schema version (must be [`ASSET_GEN_CONFIG_SCHEMA`]).
    pub schema: u32,
    /// Active provider ID; when `Some`, must name a provider listed in [`Self::providers`].
    pub active: Option<String>,
    /// Fallback routing policy applied by [`AssetGenRegistry`].
    pub fallback: FallbackPolicy,
    /// Ordered list of provider profiles with unique, non-empty IDs.
    pub providers: Vec<ProviderProfile>,
}

impl Default for AssetGenConfig {
    fn default() -> Self {
        Self::offline_default()
    }
}

impl AssetGenConfig {
    /// Returns a safe offline-only default configuration matching
    /// [`AssetGenRegistry::with_offline_default`].
    #[must_use]
    pub fn offline_default() -> Self {
        Self {
            schema: ASSET_GEN_CONFIG_SCHEMA,
            active: Some(OFFLINE_PROVIDER_ID.to_owned()),
            fallback: FallbackPolicy::FallbackToOffline,
            providers: vec![ProviderProfile::offline(
                OFFLINE_PROVIDER_ID,
                "Offline Fallback",
            )],
        }
    }

    /// Validates schema version, provider profiles, unique non-empty IDs, and `active`.
    pub fn validate(&self) -> Result<(), AssetGenError> {
        if self.schema != ASSET_GEN_CONFIG_SCHEMA {
            return Err(AssetGenError::invalid_request(format!(
                "unsupported asset_gen config schema version {}; expected {ASSET_GEN_CONFIG_SCHEMA}",
                self.schema
            )));
        }

        let mut seen_ids = BTreeSet::new();
        for profile in &self.providers {
            profile.validate()?;
            if !seen_ids.insert(profile.id.as_str()) {
                return Err(AssetGenError::invalid_request(format!(
                    "duplicate provider id '{}' in asset_gen config",
                    profile.id
                )));
            }
        }

        if let Some(active_id) = &self.active {
            if active_id.trim().is_empty() {
                return Err(AssetGenError::invalid_request(
                    "active provider id must not be blank",
                ));
            }
            if !seen_ids.contains(active_id.as_str()) {
                return Err(AssetGenError::invalid_request(format!(
                    "active provider '{active_id}' is not listed in asset_gen config providers"
                )));
            }
        }

        Ok(())
    }

    /// Parses and validates an [`AssetGenConfig`] from a JSON string using [`crate::parse_json`].
    pub fn from_json_str(input: &str) -> Result<Self, AssetGenError> {
        if input.len() as u64 > MAX_CONFIG_FILE_BYTES {
            return Err(AssetGenError::invalid_request(format!(
                "asset_gen config size ({} bytes) exceeds maximum allowed limit ({MAX_CONFIG_FILE_BYTES} bytes / 256 KiB)",
                input.len()
            )));
        }

        let value = parse_json(input).map_err(|err| {
            AssetGenError::invalid_request(format!("failed to parse asset_gen config JSON: {err}"))
        })?;
        Self::from_json_value(&value)
    }

    /// Parses and validates an [`AssetGenConfig`] from a parsed [`JsonValue`].
    pub fn from_json_value(value: &JsonValue) -> Result<Self, AssetGenError> {
        reject_secret_keys(value, "$")?;

        let obj = value.req_object().map_err(|err| {
            AssetGenError::invalid_request(format!(
                "asset_gen config root must be a JSON object: {err}"
            ))
        })?;

        for key in obj.keys() {
            if !TOP_LEVEL_FIELDS.contains(&key.as_str()) {
                return Err(AssetGenError::invalid_request(format!(
                    "unknown field '{key}' in asset_gen config"
                )));
            }
        }

        let schema_val = obj.get("schema").ok_or_else(|| {
            AssetGenError::invalid_request("missing required field 'schema' in asset_gen config")
        })?;
        let schema = schema_val.req_u32().map_err(|err| {
            AssetGenError::invalid_request(format!(
                "asset_gen config field 'schema' must be a non-negative integer: {err}"
            ))
        })?;

        let active = opt_str_field(obj, "active", "asset_gen config")?;

        let fallback = match obj.get("fallback") {
            None => FallbackPolicy::default(),
            Some(v) => {
                let s = v.req_str().map_err(|err| {
                    AssetGenError::invalid_request(format!(
                        "asset_gen config field 'fallback' must be a string: {err}"
                    ))
                })?;
                parse_fallback_policy(s)?
            }
        };

        let providers_val = obj.get("providers").ok_or_else(|| {
            AssetGenError::invalid_request(
                "missing required field 'providers' in asset_gen config",
            )
        })?;
        let providers_arr = providers_val.req_array().map_err(|err| {
            AssetGenError::invalid_request(format!(
                "asset_gen config field 'providers' must be an array: {err}"
            ))
        })?;

        let mut providers = Vec::with_capacity(providers_arr.len());
        for (idx, item) in providers_arr.iter().enumerate() {
            providers.push(ProviderProfile::from_json_value(item, idx)?);
        }

        let config = Self {
            schema,
            active,
            fallback,
            providers,
        };
        config.validate()?;
        Ok(config)
    }

    /// Loads and validates an [`AssetGenConfig`] from a regular file on disk.
    ///
    /// Refuses symlinks (checked via [`fs::symlink_metadata`]), non-regular files, and files
    /// exceeding [`MAX_CONFIG_FILE_BYTES`] (256 KiB).
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self, AssetGenError> {
        let path = path.as_ref();
        let meta = fs::symlink_metadata(path).map_err(|err| {
            AssetGenError::invalid_request(format!(
                "failed to stat asset_gen config '{}': {err}",
                path.display()
            ))
        })?;

        if meta.file_type().is_symlink() {
            return Err(AssetGenError::invalid_request(format!(
                "refusing to load asset_gen config '{}': symlinks are not allowed",
                path.display()
            )));
        }
        if !meta.file_type().is_file() {
            return Err(AssetGenError::invalid_request(format!(
                "refusing to load asset_gen config '{}': path must be a regular file",
                path.display()
            )));
        }
        if meta.len() > MAX_CONFIG_FILE_BYTES {
            return Err(AssetGenError::invalid_request(format!(
                "refusing to load asset_gen config '{}': file size ({} bytes) exceeds limit ({MAX_CONFIG_FILE_BYTES} bytes / 256 KiB)",
                path.display(),
                meta.len()
            )));
        }

        let file = File::open(path).map_err(|err| {
            AssetGenError::invalid_request(format!(
                "failed to open asset_gen config '{}': {err}",
                path.display()
            ))
        })?;

        let opened_meta = file.metadata().map_err(|err| {
            AssetGenError::invalid_request(format!(
                "failed to inspect opened asset_gen config '{}': {err}",
                path.display()
            ))
        })?;
        if !opened_meta.file_type().is_file() {
            return Err(AssetGenError::invalid_request(format!(
                "refusing to load asset_gen config '{}': opened path is not a regular file",
                path.display()
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.dev() != opened_meta.dev() || meta.ino() != opened_meta.ino() {
                return Err(AssetGenError::invalid_request(format!(
                    "refusing to load asset_gen config '{}': file changed while opening",
                    path.display()
                )));
            }
        }

        let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
        file.take(MAX_CONFIG_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|err| {
                AssetGenError::invalid_request(format!(
                    "failed to read asset_gen config '{}': {err}",
                    path.display()
                ))
            })?;

        if bytes.len() as u64 > MAX_CONFIG_FILE_BYTES {
            return Err(AssetGenError::invalid_request(format!(
                "refusing to load asset_gen config '{}': file size exceeds limit ({MAX_CONFIG_FILE_BYTES} bytes / 256 KiB)",
                path.display()
            )));
        }

        let text = String::from_utf8(bytes).map_err(|err| {
            AssetGenError::invalid_request(format!(
                "asset_gen config '{}' is not valid UTF-8: {err}",
                path.display()
            ))
        })?;

        Self::from_json_str(&text)
    }

    /// Loads an [`AssetGenConfig`] using environment variables via an injected lookup function.
    ///
    /// Delegates to [`load_from_env`].
    pub fn load_from_env<F: Fn(&str) -> Option<String>>(
        get_env: F,
    ) -> Result<Option<Self>, AssetGenError> {
        load_from_env(get_env)
    }

    /// Serializes this configuration into a [`JsonValue`].
    pub fn to_json_value(&self) -> Result<JsonValue, AssetGenError> {
        self.validate()?;
        let mut map = BTreeMap::new();
        map.insert("schema".to_owned(), JsonValue::Int(i64::from(self.schema)));
        map.insert(
            "active".to_owned(),
            match &self.active {
                Some(id) => JsonValue::String(id.clone()),
                None => JsonValue::Null,
            },
        );
        map.insert(
            "fallback".to_owned(),
            JsonValue::String(fallback_policy_as_str(self.fallback).to_owned()),
        );
        let mut providers = Vec::with_capacity(self.providers.len());
        for profile in &self.providers {
            providers.push(profile.to_json_value()?);
        }
        map.insert("providers".to_owned(), JsonValue::Array(providers));
        Ok(JsonValue::Object(map))
    }

    /// Serializes this configuration into deterministic canonical JSON.
    pub fn to_json(&self) -> Result<String, AssetGenError> {
        let value = self.to_json_value()?;
        to_json_canonical(&value).map_err(|err| {
            AssetGenError::invalid_request(format!("failed to serialize asset_gen config: {err}"))
        })
    }

    /// Serializes this configuration into deterministic 2-space pretty JSON.
    pub fn to_json_pretty(&self) -> Result<String, AssetGenError> {
        let value = self.to_json_value()?;
        to_json_pretty(&value).map_err(|err| {
            AssetGenError::invalid_request(format!("failed to serialize asset_gen config: {err}"))
        })
    }

    /// Constructs an [`AssetGenRegistry`] containing all configured providers, active selection,
    /// and fallback policy.
    ///
    /// Never spawns subprocesses or opens network sockets at load time.
    pub fn build_registry(&self) -> Result<AssetGenRegistry, AssetGenError> {
        self.validate()?;

        let mut registry = AssetGenRegistry::new();
        registry.set_fallback_policy(self.fallback);

        for profile in &self.providers {
            let provider = profile.build_provider()?;
            registry.register(provider);
        }

        if let Some(active_id) = &self.active {
            registry.set_active(active_id.clone())?;
        }

        Ok(registry)
    }
}

/// Loads an optional [`AssetGenConfig`] using an injected environment lookup closure.
///
/// Reads [`ENV_ASSET_GEN_CONFIG`] (`FORGE_ASSET_GEN_CONFIG`) for the config file path and
/// optional [`ENV_ASSET_GEN_PROVIDER`] (`FORGE_ASSET_GEN_PROVIDER`) to override the active
/// provider ID (validated against the config's listed providers).
pub fn load_from_env<F: Fn(&str) -> Option<String>>(
    get_env: F,
) -> Result<Option<AssetGenConfig>, AssetGenError> {
    let Some(raw_path) = get_env(ENV_ASSET_GEN_CONFIG) else {
        return Ok(None);
    };
    if raw_path.trim().is_empty() {
        return Ok(None);
    }

    let mut config = AssetGenConfig::from_path(Path::new(&raw_path))?;

    if let Some(override_id) = get_env(ENV_ASSET_GEN_PROVIDER) {
        if override_id.trim().is_empty() {
            return Err(AssetGenError::invalid_request(format!(
                "{ENV_ASSET_GEN_PROVIDER} must not be blank"
            )));
        }
        config.active = Some(override_id);
        config.validate()?;
    }

    Ok(Some(config))
}

struct NamedOfflineProvider {
    id: String,
    display_name: String,
}

impl NamedOfflineProvider {
    fn offline_error(&self, op: AssetGenOperation) -> AssetGenError {
        AssetGenError::offline(
            Some(self.id.as_str()),
            format!(
                "cannot run {}: provider '{}' is configured as offline",
                op.as_str(),
                self.id
            ),
        )
    }
}

impl AssetGenProvider for NamedOfflineProvider {
    fn info(&self) -> AssetGenProviderInfo {
        AssetGenProviderInfo {
            id: self.id.clone(),
            display_name: self.display_name.clone(),
            kind: "offline".to_owned(),
            endpoint: None,
            capabilities: AssetGenCapabilities::default(),
        }
    }

    fn health_check(&self) -> AssetGenHealth {
        AssetGenHealth {
            provider_id: self.id.clone(),
            state: AssetGenHealthState::Offline,
            latency_ms: Some(0),
            message: format!("provider '{}' is configured as offline", self.id),
            active_jobs: 0,
        }
    }

    fn generate_image(
        &self,
        req: &GenerateImageRequest,
    ) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        Err(self.offline_error(AssetGenOperation::GenerateImage))
    }

    fn edit_image(&self, req: &EditImageRequest) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        Err(self.offline_error(AssetGenOperation::EditImage))
    }

    fn image_to_3d(&self, req: &ImageTo3dRequest) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        Err(self.offline_error(AssetGenOperation::ImageTo3d))
    }

    fn remove_bg(&self, req: &RemoveBgRequest) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        Err(self.offline_error(AssetGenOperation::RemoveBg))
    }

    fn job_status(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        Err(AssetGenError::job_not_found(Some(self.id.as_str()), job_id))
    }

    fn cancel_job(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        Err(AssetGenError::job_not_found(Some(self.id.as_str()), job_id))
    }
}

fn is_secret_key(key: &str) -> bool {
    let compact: String = key
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    FORBIDDEN_SECRET_SUBSTRINGS
        .iter()
        .any(|needle| compact.contains(needle))
}

fn reject_secret_keys(value: &JsonValue, path: &str) -> Result<(), AssetGenError> {
    match value {
        JsonValue::Object(map) => {
            for (key, child) in map {
                let child_path = format!("{path}.{key}");
                if is_secret_key(key) {
                    return Err(AssetGenError::invalid_request(format!(
                        "secrets are disallowed in asset_gen config: forbidden field '{key}' at '{child_path}'"
                    )));
                }
                reject_secret_keys(child, &child_path)?;
            }
        }
        JsonValue::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let item_path = format!("{path}[{idx}]");
                reject_secret_keys(item, &item_path)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_provider_id(id: &str) -> Result<(), AssetGenError> {
    if id.is_empty() || id.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(AssetGenError::invalid_request(format!(
            "provider id '{id}' must be non-empty without whitespace or control characters"
        )));
    }
    Ok(())
}

fn validate_program(provider_id: &str, program: &str) -> Result<(), AssetGenError> {
    if program.trim().is_empty() || program.chars().any(char::is_control) {
        return Err(AssetGenError::invalid_request(format!(
            "provider '{provider_id}' program must be non-blank without control characters"
        )));
    }
    Ok(())
}

fn validate_work_dir(provider_id: &str, work_dir: &Path) -> Result<(), AssetGenError> {
    let Some(dir_str) = work_dir.to_str() else {
        return Err(AssetGenError::invalid_request(format!(
            "provider '{provider_id}' work_dir must be valid UTF-8"
        )));
    };
    if dir_str.trim().is_empty() || dir_str.chars().any(char::is_control) {
        return Err(AssetGenError::invalid_request(format!(
            "provider '{provider_id}' work_dir must be non-blank without control characters"
        )));
    }
    Ok(())
}

fn reject_unused_field(
    provider_id: &str,
    kind: ProfileKind,
    field: &str,
    present: bool,
) -> Result<(), AssetGenError> {
    if present {
        return Err(AssetGenError::invalid_request(format!(
            "provider '{provider_id}' (kind={kind}) does not support field '{field}'"
        )));
    }
    Ok(())
}

fn parse_operation_name(name: &str) -> Result<AssetGenOperation, AssetGenError> {
    match name {
        "generate_image" => Ok(AssetGenOperation::GenerateImage),
        "edit_image" => Ok(AssetGenOperation::EditImage),
        "image_to_3d" => Ok(AssetGenOperation::ImageTo3d),
        "remove_bg" => Ok(AssetGenOperation::RemoveBg),
        other => Err(AssetGenError::invalid_request(format!(
            "unknown workflow_templates operation '{other}'; expected one of: \
             generate_image, edit_image, image_to_3d, remove_bg"
        ))),
    }
}

fn req_str_field<'a>(
    obj: &'a BTreeMap<String, JsonValue>,
    key: &str,
    ctx: &str,
) -> Result<&'a str, AssetGenError> {
    let val = obj
        .get(key)
        .ok_or_else(|| AssetGenError::invalid_request(format!("missing field '{key}' in {ctx}")))?;
    val.req_str()
        .map_err(|err| AssetGenError::invalid_request(format!("{ctx}.{key} must be a string: {err}")))
}

fn opt_str_field(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    ctx: &str,
) -> Result<Option<String>, AssetGenError> {
    match obj.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(v) => v
            .req_str()
            .map(|s| Some(s.to_owned()))
            .map_err(|err| AssetGenError::invalid_request(format!("{ctx}.{key} must be a string: {err}"))),
    }
}

fn opt_u64_field(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    ctx: &str,
) -> Result<Option<u64>, AssetGenError> {
    match obj.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(v) => v.req_u64().map(Some).map_err(|err| {
            AssetGenError::invalid_request(format!(
                "{ctx}.{key} must be a non-negative integer: {err}"
            ))
        }),
    }
}

fn opt_str_vec_field(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    ctx: &str,
) -> Result<Vec<String>, AssetGenError> {
    let Some(val) = obj.get(key) else {
        return Ok(Vec::new());
    };
    let arr = val.req_array().map_err(|err| {
        AssetGenError::invalid_request(format!("{ctx}.{key} must be an array of strings: {err}"))
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let s = item.req_str().map_err(|err| {
            AssetGenError::invalid_request(format!("{ctx}.{key}[{idx}] must be a string: {err}"))
        })?;
        out.push(s.to_owned());
    }
    Ok(out)
}

fn opt_str_map_field(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    ctx: &str,
) -> Result<BTreeMap<String, String>, AssetGenError> {
    let Some(val) = obj.get(key) else {
        return Ok(BTreeMap::new());
    };
    let map = val.req_object().map_err(|err| {
        AssetGenError::invalid_request(format!("{ctx}.{key} must be a string map object: {err}"))
    })?;
    let mut out = BTreeMap::new();
    for (k, v) in map {
        let s = v.req_str().map_err(|err| {
            AssetGenError::invalid_request(format!(
                "{ctx}.{key}['{k}'] must be a string: {err}"
            ))
        })?;
        out.insert(k.clone(), s.to_owned());
    }
    Ok(out)
}
