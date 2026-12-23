//! Persisted Studio asset-generation provider profiles (sidecar JSON + `studio_docs`).
//!
//! Matches the frozen IW4-A provider configuration schema (`schema`, `active`, `fallback`,
//! `providers`) using `agent_api::parse_json` and existing `agent_api::asset_gen::*` +
//! `crate::asset_gen::*` public APIs.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use agent_api::asset_gen::adapters::{DEFAULT_OP_TIMEOUT_MS, HttpUrl};
use agent_api::asset_gen::{
    AssetGenOperation, AssetGenProvider, AssetGenProviderInfo, AssetGenRegistry, ComfyUiAdapter,
    ComfyUiConfig, DeterministicMockProvider, DiffusersAdapter, DiffusersConfig,
    DiffusersTransport, FallbackPolicy, MockProviderConfig, OFFLINE_PROVIDER_ID,
    OfflineFallbackProvider, OnnxTrtAdapter, OnnxTrtConfig, OnnxTrtTransport,
};
use agent_api::{JsonValue, parse_json, to_json_canonical, to_json_pretty};

/// Frozen IW4-A provider configuration schema version.
pub const PROFILE_SCHEMA_VERSION: u32 = 1;

/// Default sidecar filename stored inside a Studio project directory.
pub const PROFILES_SIDECAR_FILENAME: &str = "asset_gen_profiles.json";

/// Canonical `StudioSessionData::studio_docs` key for embedded provider profiles.
pub const PROFILES_STUDIO_DOC_KEY: &str = "asset_gen_profiles";

/// Maximum accepted profile JSON payload size on load (256 KiB).
pub const MAX_PROFILE_FILE_BYTES: usize = 256 * 1024;

const ALLOWED_ROOT_FIELDS: &[&str] = &["schema", "active", "fallback", "providers"];
const ALLOWED_PROVIDER_FIELDS: &[&str] = &[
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
    "secret",
    "apikey",
    "token",
    "password",
    "passwd",
    "privatekey",
    "credential",
    "authorization",
    "bearer",
    "authheader",
    "authkey",
    "accesskey",
];

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Errors returned while parsing, validating, loading, saving, or applying provider profiles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetGenProfileError {
    Io {
        path: PathBuf,
        message: String,
    },
    SymlinkRefused {
        path: PathBuf,
    },
    NotARegularFile {
        path: PathBuf,
    },
    FileTooLarge {
        path: PathBuf,
        len: u64,
        max_bytes: usize,
    },
    PayloadTooLarge {
        len: usize,
        max_bytes: usize,
    },
    InvalidUtf8 {
        path: PathBuf,
        message: String,
    },
    InvalidJson {
        message: String,
    },
    UnsupportedSchema {
        found: u32,
        expected: u32,
    },
    SecretFieldRejected {
        location: String,
        field: String,
    },
    UnknownField {
        location: String,
        field: String,
    },
    Validation {
        message: String,
    },
    InvalidStudioDocKey {
        found: String,
        expected: String,
    },
    ProviderApply {
        message: String,
    },
}

impl fmt::Display for AssetGenProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, message } => {
                write!(f, "profile I/O error at '{}': {message}", path.display())
            }
            Self::SymlinkRefused { path } => {
                write!(f, "refusing symlink path '{}'", path.display())
            }
            Self::NotARegularFile { path } => {
                write!(f, "profile path '{}' is not a regular file", path.display())
            }
            Self::FileTooLarge {
                path,
                len,
                max_bytes,
            } => write!(
                f,
                "profile file '{}' is {len} bytes, exceeding the {max_bytes}-byte limit",
                path.display()
            ),
            Self::PayloadTooLarge { len, max_bytes } => write!(
                f,
                "profile payload is {len} bytes, exceeding the {max_bytes}-byte limit"
            ),
            Self::InvalidUtf8 { path, message } => write!(
                f,
                "profile file '{}' is not valid UTF-8: {message}",
                path.display()
            ),
            Self::InvalidJson { message } => write!(f, "invalid profile JSON: {message}"),
            Self::UnsupportedSchema { found, expected } => write!(
                f,
                "unsupported profile schema version {found} (expected {expected})"
            ),
            Self::SecretFieldRejected { location, field } => write!(
                f,
                "secret/credential field '{field}' is forbidden in provider profile config at {location}"
            ),
            Self::UnknownField { location, field } => {
                write!(f, "unknown field '{field}' in provider profile config at {location}")
            }
            Self::Validation { message } => write!(f, "invalid provider profile: {message}"),
            Self::InvalidStudioDocKey { found, expected } => write!(
                f,
                "unexpected studio_doc key '{found}' (expected '{expected}')"
            ),
            Self::ProviderApply { message } => {
                write!(f, "failed to apply provider profiles to controller: {message}")
            }
        }
    }
}

impl Error for AssetGenProfileError {}

/// Provider backend kind matching the frozen IW4-A schema.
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
    /// All supported profile kinds in canonical order.
    pub const ALL: [Self; 7] = [
        Self::Offline,
        Self::Mock,
        Self::DiffusersHttp,
        Self::DiffusersSubprocess,
        Self::OnnxTrtCli,
        Self::OnnxTrtHttp,
        Self::ComfyUi,
    ];

    /// Canonical snake_case JSON representation.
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

    /// Strict inverse of [`Self::as_str`].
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

/// Single persisted provider profile entry matching the frozen IW4-A schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderProfile {
    pub id: String,
    pub display_name: String,
    pub kind: ProfileKind,
    pub endpoint: Option<String>,
    pub program: Option<String>,
    pub args: Vec<String>,
    pub work_dir: Option<PathBuf>,
    pub timeout_ms: Option<u64>,
    pub workflow_templates: BTreeMap<AssetGenOperation, String>,
}

impl ProviderProfile {
    /// Constructs the canonical offline fallback profile.
    #[must_use]
    pub fn offline() -> Self {
        Self {
            id: OFFLINE_PROVIDER_ID.to_owned(),
            display_name: "Offline Fallback".to_owned(),
            kind: ProfileKind::Offline,
            endpoint: None,
            program: None,
            args: Vec::new(),
            work_dir: None,
            timeout_ms: None,
            workflow_templates: BTreeMap::new(),
        }
    }

    /// Constructs a deterministic local mock provider profile.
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

    /// Constructs a Diffusers HTTP provider profile.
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

    /// Constructs a Diffusers subprocess provider profile.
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

    /// Constructs an ONNX Runtime / TensorRT CLI provider profile.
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

    /// Constructs an ONNX Runtime / TensorRT HTTP provider profile.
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

    /// Constructs a ComfyUI HTTP provider profile with operation workflow templates.
    #[must_use]
    pub fn comfyui(
        id: impl Into<String>,
        display_name: impl Into<String>,
        endpoint: impl Into<String>,
        workflow_templates: BTreeMap<AssetGenOperation, String>,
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

    /// Validates invariants for this profile without connecting to endpoints or spawning binaries.
    pub fn validate(&self) -> Result<(), AssetGenProfileError> {
        if self.id.is_empty() || self.id.trim().is_empty() {
            return Err(validation_err("provider id must not be empty or blank"));
        }
        if self.id.trim() != self.id || self.id.chars().any(char::is_control) {
            return Err(validation_err(format!(
                "provider id {:?} must not contain leading/trailing whitespace or control characters",
                self.id
            )));
        }
        if self.display_name.is_empty() || self.display_name.trim().is_empty() {
            return Err(validation_err(format!(
                "provider '{}' display_name must not be empty or blank",
                self.id
            )));
        }
        if self.display_name.chars().any(char::is_control) {
            return Err(validation_err(format!(
                "provider '{}' display_name must not contain control characters",
                self.id
            )));
        }
        if let Some(ms) = self.timeout_ms {
            if ms == 0 {
                return Err(validation_err(format!(
                    "provider '{}' timeout_ms must be greater than zero",
                    self.id
                )));
            }
            if i64::try_from(ms).is_err() {
                return Err(validation_err(format!(
                    "provider '{}' timeout_ms exceeds JSON i64 range",
                    self.id
                )));
            }
        }
        for arg in &self.args {
            if arg.contains('\0') {
                return Err(validation_err(format!(
                    "provider '{}' args must not contain NUL bytes",
                    self.id
                )));
            }
        }
        if let Some(dir) = &self.work_dir {
            let text = dir.to_string_lossy();
            if text.trim().is_empty() || text.contains('\0') {
                return Err(validation_err(format!(
                    "provider '{}' work_dir must not be empty or contain NUL bytes",
                    self.id
                )));
            }
        }

        match self.kind {
            ProfileKind::Offline => {
                if self.id != OFFLINE_PROVIDER_ID {
                    return Err(validation_err(format!(
                        "offline profile must use id '{OFFLINE_PROVIDER_ID}', found '{}'",
                        self.id
                    )));
                }
                reject_if_some(&self.id, "endpoint", self.endpoint.as_ref())?;
                reject_if_some(&self.id, "program", self.program.as_ref())?;
                reject_if_non_empty(&self.id, "args", &self.args)?;
                reject_if_some(&self.id, "work_dir", self.work_dir.as_ref())?;
                reject_if_templates_non_empty(&self.id, &self.workflow_templates)?;
            }
            ProfileKind::Mock => {
                if let Some(ep) = &self.endpoint
                    && (!ep.starts_with("mock://")
                        || ep.chars().any(|c| c.is_control() || c.is_whitespace()))
                {
                    return Err(validation_err(format!(
                        "mock provider '{}' endpoint must be null or a mock:// URI",
                        self.id
                    )));
                }
                reject_if_some(&self.id, "program", self.program.as_ref())?;
                reject_if_non_empty(&self.id, "args", &self.args)?;
                reject_if_some(&self.id, "work_dir", self.work_dir.as_ref())?;
                reject_if_templates_non_empty(&self.id, &self.workflow_templates)?;
            }
            ProfileKind::DiffusersHttp | ProfileKind::OnnxTrtHttp => {
                validate_required_http_endpoint(&self.id, self.endpoint.as_deref())?;
                reject_if_some(&self.id, "program", self.program.as_ref())?;
                reject_if_non_empty(&self.id, "args", &self.args)?;
                reject_if_some(&self.id, "work_dir", self.work_dir.as_ref())?;
                reject_if_templates_non_empty(&self.id, &self.workflow_templates)?;
            }
            ProfileKind::DiffusersSubprocess => {
                validate_required_program(&self.id, self.program.as_deref())?;
                reject_if_some(&self.id, "endpoint", self.endpoint.as_ref())?;
                reject_if_some(&self.id, "work_dir", self.work_dir.as_ref())?;
                reject_if_templates_non_empty(&self.id, &self.workflow_templates)?;
            }
            ProfileKind::OnnxTrtCli => {
                validate_required_program(&self.id, self.program.as_deref())?;
                reject_if_some(&self.id, "endpoint", self.endpoint.as_ref())?;
                reject_if_templates_non_empty(&self.id, &self.workflow_templates)?;
            }
            ProfileKind::ComfyUi => {
                validate_required_http_endpoint(&self.id, self.endpoint.as_deref())?;
                reject_if_some(&self.id, "program", self.program.as_ref())?;
                reject_if_non_empty(&self.id, "args", &self.args)?;
                reject_if_some(&self.id, "work_dir", self.work_dir.as_ref())?;
                for (op, template) in &self.workflow_templates {
                    if template.trim().is_empty() {
                        return Err(validation_err(format!(
                            "comfyui provider '{}' workflow template for '{}' must not be blank",
                            self.id,
                            op.as_str()
                        )));
                    }
                }
            }
        }
        Ok(())
    }

    /// Builds a live [`AssetGenProvider`] adapter from this profile without spawning processes or
    /// initiating network connections.
    pub fn build_provider(&self) -> Result<Box<dyn AssetGenProvider>, AssetGenProfileError> {
        self.validate()?;
        let timeout_ms = self.timeout_ms.unwrap_or(DEFAULT_OP_TIMEOUT_MS);

        let provider: Box<dyn AssetGenProvider> = match self.kind {
            ProfileKind::Offline => Box::new(OfflineFallbackProvider::new()),
            ProfileKind::Mock => Box::new(DeterministicMockProvider::new(MockProviderConfig {
                provider_id: self.id.clone(),
                display_name: self.display_name.clone(),
                ..MockProviderConfig::default()
            })),
            ProfileKind::DiffusersHttp => {
                let endpoint = self
                    .endpoint
                    .clone()
                    .ok_or_else(|| validation_err("diffusers_http requires endpoint"))?;
                let mut cfg = DiffusersConfig::http(self.id.clone(), endpoint);
                cfg.display_name = self.display_name.clone();
                if let DiffusersTransport::Http {
                    timeout_ms: ref mut cfg_timeout,
                    ..
                } = cfg.transport
                {
                    *cfg_timeout = timeout_ms;
                }
                Box::new(DiffusersAdapter::new(cfg))
            }
            ProfileKind::DiffusersSubprocess => {
                let program = self
                    .program
                    .clone()
                    .ok_or_else(|| validation_err("diffusers_subprocess requires program"))?;
                let mut cfg =
                    DiffusersConfig::subprocess(self.id.clone(), program, self.args.clone());
                cfg.display_name = self.display_name.clone();
                if let DiffusersTransport::Subprocess {
                    timeout_ms: ref mut cfg_timeout,
                    ..
                } = cfg.transport
                {
                    *cfg_timeout = timeout_ms;
                }
                Box::new(DiffusersAdapter::new(cfg))
            }
            ProfileKind::OnnxTrtCli => {
                let program = self
                    .program
                    .clone()
                    .ok_or_else(|| validation_err("onnx_trt_cli requires program"))?;
                let mut cfg = OnnxTrtConfig::cli(self.id.clone(), program, self.args.clone());
                cfg.display_name = self.display_name.clone();
                if let OnnxTrtTransport::Cli {
                    work_dir: ref mut cfg_work_dir,
                    timeout_ms: ref mut cfg_timeout,
                    ..
                } = cfg.transport
                {
                    *cfg_work_dir = self.work_dir.clone();
                    *cfg_timeout = timeout_ms;
                }
                Box::new(OnnxTrtAdapter::new(cfg))
            }
            ProfileKind::OnnxTrtHttp => {
                let endpoint = self
                    .endpoint
                    .clone()
                    .ok_or_else(|| validation_err("onnx_trt_http requires endpoint"))?;
                let mut cfg = OnnxTrtConfig::http(self.id.clone(), endpoint);
                cfg.display_name = self.display_name.clone();
                if let OnnxTrtTransport::Http {
                    timeout_ms: ref mut cfg_timeout,
                    ..
                } = cfg.transport
                {
                    *cfg_timeout = timeout_ms;
                }
                Box::new(OnnxTrtAdapter::new(cfg))
            }
            ProfileKind::ComfyUi => {
                let endpoint = self
                    .endpoint
                    .clone()
                    .ok_or_else(|| validation_err("comfyui requires endpoint"))?;
                let mut cfg = ComfyUiConfig::new(self.id.clone(), endpoint);
                cfg.display_name = self.display_name.clone();
                cfg.timeout_ms = timeout_ms;
                cfg.workflow_templates = self.workflow_templates.clone();
                Box::new(ComfyUiAdapter::new(cfg))
            }
        };

        Ok(provider)
    }

    fn to_json_value(&self) -> JsonValue {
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
        map.insert(
            "endpoint".to_owned(),
            self.endpoint
                .as_ref()
                .map_or(JsonValue::Null, |v| JsonValue::String(v.clone())),
        );
        map.insert(
            "program".to_owned(),
            self.program
                .as_ref()
                .map_or(JsonValue::Null, |v| JsonValue::String(v.clone())),
        );
        map.insert(
            "args".to_owned(),
            JsonValue::Array(self.args.iter().cloned().map(JsonValue::String).collect()),
        );
        map.insert(
            "work_dir".to_owned(),
            self.work_dir.as_ref().map_or(JsonValue::Null, |p| {
                JsonValue::String(p.to_string_lossy().into_owned())
            }),
        );
        map.insert(
            "timeout_ms".to_owned(),
            self.timeout_ms.map_or(JsonValue::Null, |ms| {
                JsonValue::Int(i64::try_from(ms).unwrap_or(i64::MAX))
            }),
        );
        let mut templates = BTreeMap::new();
        for (op, template) in &self.workflow_templates {
            templates.insert(op.as_str().to_owned(), JsonValue::String(template.clone()));
        }
        map.insert(
            "workflow_templates".to_owned(),
            JsonValue::Object(templates),
        );
        JsonValue::Object(map)
    }

    fn from_json_value(value: &JsonValue, idx: usize) -> Result<Self, AssetGenProfileError> {
        let location = format!("providers[{idx}]");
        let obj = value.as_object().ok_or_else(|| {
            AssetGenProfileError::Validation {
                message: format!("{location} must be a JSON object"),
            }
        })?;

        reject_secret_and_unknown_fields(obj, &location, ALLOWED_PROVIDER_FIELDS)?;

        let id = req_string(obj, "id", &location)?;
        let display_name = req_string(obj, "display_name", &location)?;
        let kind_str = req_string(obj, "kind", &location)?;
        let kind = ProfileKind::from_name(&kind_str).ok_or_else(|| {
            validation_err(format!("{location}.kind has unsupported value '{kind_str}'"))
        })?;
        let endpoint = opt_string(obj, "endpoint", &location)?;
        let program = opt_string(obj, "program", &location)?;
        let args = opt_string_vec(obj, "args", &location)?;
        let work_dir = opt_string(obj, "work_dir", &location)?.map(PathBuf::from);
        let timeout_ms = opt_u64(obj, "timeout_ms", &location)?;
        let workflow_templates = opt_workflow_templates(obj, &location)?;

        Ok(Self {
            id,
            display_name,
            kind,
            endpoint,
            program,
            args,
            work_dir,
            timeout_ms,
            workflow_templates,
        })
    }
}

/// Persisted Studio provider profile store matching the frozen IW4-A schema.
///
/// Supports atomic sidecar file persistence (`asset_gen_profiles.json`), `StudioSessionData`
/// project-doc embedding (`studio_docs`), and controller apply/capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetGenProfileStore {
    pub schema: u32,
    pub active: Option<String>,
    pub fallback: FallbackPolicy,
    pub providers: Vec<ProviderProfile>,
}

impl Default for AssetGenProfileStore {
    fn default() -> Self {
        Self::offline_default()
    }
}

impl AssetGenProfileStore {
    /// Returns the safe offline-only default profile store.
    #[must_use]
    pub fn offline_default() -> Self {
        Self {
            schema: PROFILE_SCHEMA_VERSION,
            active: Some(OFFLINE_PROVIDER_ID.to_owned()),
            fallback: FallbackPolicy::FallbackToOffline,
            providers: vec![ProviderProfile::offline()],
        }
    }

    /// Returns the canonical sidecar path (`<project_dir>/asset_gen_profiles.json`).
    #[must_use]
    pub fn sidecar_path(project_dir: &Path) -> PathBuf {
        project_dir.join(PROFILES_SIDECAR_FILENAME)
    }

    /// Validates schema version, provider profiles, unique IDs, and active-provider reference.
    pub fn validate(&self) -> Result<(), AssetGenProfileError> {
        if self.schema != PROFILE_SCHEMA_VERSION {
            return Err(AssetGenProfileError::UnsupportedSchema {
                found: self.schema,
                expected: PROFILE_SCHEMA_VERSION,
            });
        }

        let mut seen_ids = BTreeSet::new();
        for profile in &self.providers {
            profile.validate()?;
            if !seen_ids.insert(profile.id.as_str()) {
                return Err(validation_err(format!(
                    "duplicate provider id '{}'",
                    profile.id
                )));
            }
        }

        if let Some(active_id) = &self.active {
            if active_id.trim().is_empty() {
                return Err(validation_err("active provider id must not be blank"));
            }
            if !seen_ids.contains(active_id.as_str()) {
                return Err(validation_err(format!(
                    "active provider '{active_id}' is not listed in providers"
                )));
            }
        }

        Ok(())
    }

    /// Parses and strictly validates a profile store from JSON text.
    ///
    /// Rejects payloads larger than [`MAX_PROFILE_FILE_BYTES`], unknown fields, and secret/token
    /// fields anywhere in the schema.
    pub fn from_json_str(input: &str) -> Result<Self, AssetGenProfileError> {
        if input.len() > MAX_PROFILE_FILE_BYTES {
            return Err(AssetGenProfileError::PayloadTooLarge {
                len: input.len(),
                max_bytes: MAX_PROFILE_FILE_BYTES,
            });
        }

        let value = parse_json(input).map_err(|err| AssetGenProfileError::InvalidJson {
            message: err.to_string(),
        })?;
        let root = value.as_object().ok_or_else(|| {
            validation_err("provider profile document must be a JSON object")
        })?;

        reject_secret_and_unknown_fields(root, "$", ALLOWED_ROOT_FIELDS)?;

        let schema = req_u32(root, "schema", "$")?;
        if schema != PROFILE_SCHEMA_VERSION {
            return Err(AssetGenProfileError::UnsupportedSchema {
                found: schema,
                expected: PROFILE_SCHEMA_VERSION,
            });
        }

        let active = opt_string(root, "active", "$")?;
        let fallback = match root.get("fallback") {
            None => FallbackPolicy::FallbackToOffline,
            Some(val) => {
                let raw = val.as_str().ok_or_else(|| {
                    validation_err("$.fallback must be a string")
                })?;
                parse_fallback_policy(raw).ok_or_else(|| {
                    validation_err(format!("$.fallback has unsupported value '{raw}'"))
                })?
            }
        };

        let providers_arr = root
            .get("providers")
            .ok_or_else(|| validation_err("missing required field '$.providers'"))?
            .as_array()
            .ok_or_else(|| validation_err("$.providers must be a JSON array"))?;

        let mut providers = Vec::with_capacity(providers_arr.len());
        for (idx, item) in providers_arr.iter().enumerate() {
            providers.push(ProviderProfile::from_json_value(item, idx)?);
        }

        let store = Self {
            schema,
            active,
            fallback,
            providers,
        };
        store.validate()?;
        Ok(store)
    }

    /// Serializes this store to deterministic pretty-printed JSON after validating invariants.
    pub fn to_json_pretty(&self) -> Result<String, AssetGenProfileError> {
        self.validate()?;
        let mut text = to_json_pretty(&self.to_json_value_unchecked()).map_err(|err| {
            AssetGenProfileError::InvalidJson {
                message: err.to_string(),
            }
        })?;
        text.push('\n');
        if text.len() > MAX_PROFILE_FILE_BYTES {
            return Err(AssetGenProfileError::PayloadTooLarge {
                len: text.len(),
                max_bytes: MAX_PROFILE_FILE_BYTES,
            });
        }
        Ok(text)
    }

    /// Serializes this store to deterministic compact canonical JSON after validating invariants.
    pub fn to_json_canonical(&self) -> Result<String, AssetGenProfileError> {
        self.validate()?;
        let text = to_json_canonical(&self.to_json_value_unchecked()).map_err(|err| {
            AssetGenProfileError::InvalidJson {
                message: err.to_string(),
            }
        })?;
        if text.len() > MAX_PROFILE_FILE_BYTES {
            return Err(AssetGenProfileError::PayloadTooLarge {
                len: text.len(),
                max_bytes: MAX_PROFILE_FILE_BYTES,
            });
        }
        Ok(text)
    }

    /// Loads `<project_dir>/asset_gen_profiles.json`, refusing symlinks and files over 256 KiB.
    pub fn load_from_project_dir(project_dir: &Path) -> Result<Self, AssetGenProfileError> {
        ensure_non_symlink_dir(project_dir)?;
        Self::load_from_path(&Self::sidecar_path(project_dir))
    }

    /// Loads a profile store directly from `path`, refusing symlinks, non-regular files, and files
    /// over [`MAX_PROFILE_FILE_BYTES`].
    pub fn load_from_path(path: &Path) -> Result<Self, AssetGenProfileError> {
        let meta = fs::symlink_metadata(path).map_err(|err| io_err(path, err))?;
        if meta.file_type().is_symlink() {
            return Err(AssetGenProfileError::SymlinkRefused {
                path: path.to_owned(),
            });
        }
        if !meta.file_type().is_file() {
            return Err(AssetGenProfileError::NotARegularFile {
                path: path.to_owned(),
            });
        }
        if meta.len() > MAX_PROFILE_FILE_BYTES as u64 {
            return Err(AssetGenProfileError::FileTooLarge {
                path: path.to_owned(),
                len: meta.len(),
                max_bytes: MAX_PROFILE_FILE_BYTES,
            });
        }

        let file = fs::File::open(path).map_err(|err| io_err(path, err))?;
        let file_meta = file.metadata().map_err(|err| io_err(path, err))?;
        if !file_meta.is_file() {
            return Err(AssetGenProfileError::NotARegularFile {
                path: path.to_owned(),
            });
        }

        let mut bytes = Vec::new();
        file.take(MAX_PROFILE_FILE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|err| io_err(path, err))?;
        if bytes.len() > MAX_PROFILE_FILE_BYTES {
            return Err(AssetGenProfileError::FileTooLarge {
                path: path.to_owned(),
                len: bytes.len() as u64,
                max_bytes: MAX_PROFILE_FILE_BYTES,
            });
        }

        let text = String::from_utf8(bytes).map_err(|err| AssetGenProfileError::InvalidUtf8 {
            path: path.to_owned(),
            message: err.to_string(),
        })?;
        Self::from_json_str(&text)
    }

    /// Loads `<project_dir>/asset_gen_profiles.json`, returning [`Self::offline_default`] when the
    /// sidecar is absent or corrupt.
    ///
    /// - Missing sidecar inside a valid project folder returns `(offline_default(), None)`.
    /// - Corrupt, oversized, or symlinked sidecars return `(offline_default(), Some(error))` so
    ///   Studio can keep editing offline while surfacing a clear diagnostic.
    #[must_use]
    pub fn load_or_offline_default(project_dir: &Path) -> (Self, Option<AssetGenProfileError>) {
        if let Err(err) = ensure_non_symlink_dir(project_dir) {
            return (Self::offline_default(), Some(err));
        }
        let sidecar = Self::sidecar_path(project_dir);
        match fs::symlink_metadata(&sidecar) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => (Self::offline_default(), None),
            _ => match Self::load_from_path(&sidecar) {
                Ok(store) => (store, None),
                Err(err) => (Self::offline_default(), Some(err)),
            },
        }
    }

    /// Atomically saves this store to `<project_dir>/asset_gen_profiles.json` via a sibling temp
    /// file and rename. Refuses symlinks and never clobbers an existing valid file on error.
    pub fn save_to_project_dir(&self, project_dir: &Path) -> Result<PathBuf, AssetGenProfileError> {
        let target = Self::sidecar_path(project_dir);
        self.save_to_path(&target)?;
        Ok(target)
    }

    /// Atomically saves this store to `path` via a sibling temp file and rename.
    ///
    /// Validates and serializes the payload before touching the filesystem, refuses symlinks on
    /// both the parent directory and target path, and removes any staged temp file on failure so
    /// an existing valid file is never clobbered.
    pub fn save_to_path(&self, path: &Path) -> Result<(), AssetGenProfileError> {
        let serialized = self.to_json_pretty()?;

        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));

        match fs::symlink_metadata(parent) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(AssetGenProfileError::SymlinkRefused {
                        path: parent.to_owned(),
                    });
                }
                if !meta.is_dir() {
                    return Err(AssetGenProfileError::Io {
                        path: parent.to_owned(),
                        message: "parent path is not a directory".to_owned(),
                    });
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                fs::create_dir_all(parent).map_err(|create_err| io_err(parent, create_err))?;
            }
            Err(err) => return Err(io_err(parent, err)),
        }

        ensure_target_not_symlink_or_dir(path)?;

        let (tmp_path, mut tmp_file) = create_unique_temp_file(parent, path)?;
        let write_result = (|| -> io::Result<()> {
            tmp_file.write_all(serialized.as_bytes())?;
            tmp_file.flush()?;
            tmp_file.sync_all()?;
            Ok(())
        })();

        drop(tmp_file);

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(io_err(&tmp_path, err));
        }

        if let Err(err) = ensure_target_not_symlink_or_dir(path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        if let Err(err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(io_err(path, err));
        }

        Ok(())
    }

    /// Produces a `(key, payload)` pair suitable for `StudioSessionData::studio_docs`.
    #[must_use]
    pub fn to_studio_doc(&self) -> (String, String) {
        let payload = to_json_canonical(&self.to_json_value_unchecked())
            .expect("AssetGenProfileStore JSON contains no non-finite floats");
        (PROFILES_STUDIO_DOC_KEY.to_owned(), payload)
    }

    /// Parses and validates a profile store from a `StudioSessionData::studio_docs` entry.
    pub fn from_studio_doc(key: &str, payload: &str) -> Result<Self, AssetGenProfileError> {
        if key != PROFILES_STUDIO_DOC_KEY {
            return Err(AssetGenProfileError::InvalidStudioDocKey {
                found: key.to_owned(),
                expected: PROFILES_STUDIO_DOC_KEY.to_owned(),
            });
        }
        Self::from_json_str(payload)
    }

    /// Builds a standalone [`AssetGenRegistry`] from this store without probing external backends.
    pub fn build_registry(&self) -> Result<AssetGenRegistry, AssetGenProfileError> {
        let built = self.build_all_providers()?;
        let mut registry = AssetGenRegistry::new();
        for provider in built {
            registry.register(provider);
        }
        registry.set_fallback_policy(self.fallback);
        if let Some(active_id) = &self.active {
            registry
                .set_active(active_id.as_str())
                .map_err(|err| AssetGenProfileError::ProviderApply {
                    message: err.to_string(),
                })?;
        }
        Ok(registry)
    }

    /// Replaces the provider registry of `controller` with exactly the configured providers,
    /// updates the fallback policy, and selects the active provider (`offline` when `active` is
    /// unset). Providers registered before the call are dropped, so a stale profile never
    /// lingers after a project or config switch.
    ///
    /// Validates and constructs all providers before mutating `controller` so invalid configs fail
    /// closed without partial mutation. Nothing is spawned or contacted while applying.
    pub fn apply_to_controller(
        &self,
        controller: &mut crate::asset_gen::AssetGenStudioController,
    ) -> Result<(), AssetGenProfileError> {
        controller.replace_registry(self.build_controller_registry()?);
        Ok(())
    }

    /// The registry [`Self::apply_to_controller`] installs: [`Self::build_registry`] with the
    /// `offline` provider selected when `active` is unset. Building it never spawns or contacts a
    /// backend, so project loading can validate profiles before mutating any Studio state.
    pub fn build_controller_registry(&self) -> Result<AssetGenRegistry, AssetGenProfileError> {
        let mut registry = self.build_registry()?;
        if self.active.is_none() {
            registry.set_active(OFFLINE_PROVIDER_ID).map_err(|err| {
                AssetGenProfileError::ProviderApply {
                    message: err.to_string(),
                }
            })?;
        }
        Ok(registry)
    }

    /// Converts a validated `agent_api` provider config (the file `forge-model serve --mcp
    /// --asset-gen-config` reads) into a Studio profile store. Both use the same frozen schema;
    /// the store re-validates the document with its own fail-closed rules.
    pub fn from_agent_config(
        config: &agent_api::asset_gen::config::AssetGenConfig,
    ) -> Result<Self, AssetGenProfileError> {
        let json = config
            .to_json()
            .map_err(|err| AssetGenProfileError::ProviderApply {
                message: err.to_string(),
            })?;
        Self::from_json_str(&json)
    }

    /// Captures the currently registered providers, active selection, and fallback policy from
    /// `controller` into an [`AssetGenProfileStore`].
    ///
    /// Note: [`AssetGenProviderInfo`] does not expose subprocess `args`, `work_dir`, `timeout_ms`,
    /// or ComfyUI `workflow_templates`. Use [`Self::capture_from_controller_preserving`] when an
    /// existing profile store is available to retain those transport details.
    #[must_use]
    pub fn capture_from_controller(
        controller: &crate::asset_gen::AssetGenStudioController,
    ) -> Self {
        Self::capture_from_controller_preserving(controller, None)
    }

    /// Captures live controller state while preserving non-inspectable transport fields (`args`,
    /// `work_dir`, `timeout_ms`, `workflow_templates`) from `previous` for matching `(id, kind)`
    /// profiles.
    #[must_use]
    pub fn capture_from_controller_preserving(
        controller: &crate::asset_gen::AssetGenStudioController,
        previous: Option<&Self>,
    ) -> Self {
        let registry = controller.registry();
        let mut providers = Vec::new();
        let mut seen_ids = BTreeSet::new();

        for info in registry.list_providers() {
            let Some(mut profile) = profile_from_provider_info(&info) else {
                continue;
            };
            if let Some(prev_store) = previous
                && let Some(prev) = prev_store
                    .providers
                    .iter()
                    .find(|p| p.id == profile.id && p.kind == profile.kind)
            {
                profile.args = prev.args.clone();
                profile.work_dir = prev.work_dir.clone();
                profile.timeout_ms = prev.timeout_ms;
                profile.workflow_templates = prev.workflow_templates.clone();
            }
            if seen_ids.insert(profile.id.clone()) {
                providers.push(profile);
            }
        }

        let active = registry
            .active_provider_id()
            .filter(|id| seen_ids.contains(*id))
            .map(str::to_owned);

        Self {
            schema: PROFILE_SCHEMA_VERSION,
            active,
            fallback: controller.fallback_policy(),
            providers,
        }
    }

    fn build_all_providers(&self) -> Result<Vec<Box<dyn AssetGenProvider>>, AssetGenProfileError> {
        self.validate()?;
        let mut built = Vec::with_capacity(self.providers.len());
        for profile in &self.providers {
            built.push(profile.build_provider()?);
        }
        Ok(built)
    }

    fn to_json_value_unchecked(&self) -> JsonValue {
        let mut root = BTreeMap::new();
        root.insert("schema".to_owned(), JsonValue::Int(i64::from(self.schema)));
        root.insert(
            "active".to_owned(),
            self.active
                .as_ref()
                .map_or(JsonValue::Null, |id| JsonValue::String(id.clone())),
        );
        root.insert(
            "fallback".to_owned(),
            JsonValue::String(fallback_policy_as_str(self.fallback).to_owned()),
        );
        root.insert(
            "providers".to_owned(),
            JsonValue::Array(
                self.providers
                    .iter()
                    .map(ProviderProfile::to_json_value)
                    .collect(),
            ),
        );
        JsonValue::Object(root)
    }
}

fn profile_from_provider_info(info: &AssetGenProviderInfo) -> Option<ProviderProfile> {
    let is_http_endpoint = info
        .endpoint
        .as_deref()
        .and_then(|ep| ep.get(.."http://".len()))
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"));

    match info.kind.as_str() {
        "offline" if info.id == OFFLINE_PROVIDER_ID => Some(ProviderProfile {
            id: info.id.clone(),
            display_name: info.display_name.clone(),
            kind: ProfileKind::Offline,
            endpoint: None,
            program: None,
            args: Vec::new(),
            work_dir: None,
            timeout_ms: None,
            workflow_templates: BTreeMap::new(),
        }),
        "mock" => Some(ProviderProfile::mock(
            info.id.clone(),
            info.display_name.clone(),
        )),
        "diffusers" if is_http_endpoint => Some(ProviderProfile::diffusers_http(
            info.id.clone(),
            info.display_name.clone(),
            info.endpoint.clone()?,
        )),
        "diffusers" => Some(ProviderProfile::diffusers_subprocess(
            info.id.clone(),
            info.display_name.clone(),
            info.endpoint.clone()?,
            Vec::new(),
        )),
        "onnx_trt" if is_http_endpoint => Some(ProviderProfile::onnx_trt_http(
            info.id.clone(),
            info.display_name.clone(),
            info.endpoint.clone()?,
        )),
        "onnx_trt" => Some(ProviderProfile::onnx_trt_cli(
            info.id.clone(),
            info.display_name.clone(),
            info.endpoint.clone()?,
            Vec::new(),
            None,
        )),
        "comfyui" => Some(ProviderProfile::comfyui(
            info.id.clone(),
            info.display_name.clone(),
            info.endpoint.clone()?,
            BTreeMap::new(),
        )),
        _ => None,
    }
}

const fn fallback_policy_as_str(policy: FallbackPolicy) -> &'static str {
    match policy {
        FallbackPolicy::Strict => "strict",
        FallbackPolicy::FallbackToOffline => "fallback_to_offline",
        FallbackPolicy::FallbackToFirstHealthy => "fallback_to_first_healthy",
    }
}

fn parse_fallback_policy(raw: &str) -> Option<FallbackPolicy> {
    match raw {
        "strict" => Some(FallbackPolicy::Strict),
        "fallback_to_offline" => Some(FallbackPolicy::FallbackToOffline),
        "fallback_to_first_healthy" => Some(FallbackPolicy::FallbackToFirstHealthy),
        _ => None,
    }
}

fn parse_operation(raw: &str) -> Option<AssetGenOperation> {
    match raw {
        "generate_image" => Some(AssetGenOperation::GenerateImage),
        "edit_image" => Some(AssetGenOperation::EditImage),
        "image_to_3d" => Some(AssetGenOperation::ImageTo3d),
        "remove_bg" => Some(AssetGenOperation::RemoveBg),
        _ => None,
    }
}

fn is_secret_field_name(key: &str) -> bool {
    let compact: String = key
        .to_ascii_lowercase()
        .chars()
        .filter(|c| *c != '_' && *c != '-' && *c != '.')
        .collect();
    FORBIDDEN_SECRET_SUBSTRINGS
        .iter()
        .any(|needle| compact.contains(needle))
}

fn reject_secret_and_unknown_fields(
    obj: &BTreeMap<String, JsonValue>,
    location: &str,
    allowed: &[&str],
) -> Result<(), AssetGenProfileError> {
    for key in obj.keys() {
        if is_secret_field_name(key) {
            return Err(AssetGenProfileError::SecretFieldRejected {
                location: location.to_owned(),
                field: key.clone(),
            });
        }
    }
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(AssetGenProfileError::UnknownField {
                location: location.to_owned(),
                field: key.clone(),
            });
        }
    }
    Ok(())
}

fn req_string(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    location: &str,
) -> Result<String, AssetGenProfileError> {
    obj.get(key)
        .ok_or_else(|| validation_err(format!("missing required field '{location}.{key}'")))?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| validation_err(format!("field '{location}.{key}' must be a string")))
}

fn opt_string(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    location: &str,
) -> Result<Option<String>, AssetGenProfileError> {
    match obj.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(val) => val
            .as_str()
            .map(|s| Some(s.to_owned()))
            .ok_or_else(|| validation_err(format!("field '{location}.{key}' must be a string or null"))),
    }
}

fn opt_string_vec(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    location: &str,
) -> Result<Vec<String>, AssetGenProfileError> {
    match obj.get(key) {
        None | Some(JsonValue::Null) => Ok(Vec::new()),
        Some(val) => {
            let arr = val.as_array().ok_or_else(|| {
                validation_err(format!(
                    "field '{location}.{key}' must be an array of strings or null"
                ))
            })?;
            let mut out = Vec::with_capacity(arr.len());
            for (idx, item) in arr.iter().enumerate() {
                let s = item.as_str().ok_or_else(|| {
                    validation_err(format!("field '{location}.{key}[{idx}]' must be a string"))
                })?;
                out.push(s.to_owned());
            }
            Ok(out)
        }
    }
}

fn req_u32(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    location: &str,
) -> Result<u32, AssetGenProfileError> {
    let val = obj
        .get(key)
        .ok_or_else(|| validation_err(format!("missing required field '{location}.{key}'")))?;
    let int = val.as_i64().ok_or_else(|| {
        validation_err(format!(
            "field '{location}.{key}' must be an unsigned integer"
        ))
    })?;
    u32::try_from(int).map_err(|_| {
        validation_err(format!(
            "field '{location}.{key}' must be a valid u32 integer"
        ))
    })
}

fn opt_u64(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    location: &str,
) -> Result<Option<u64>, AssetGenProfileError> {
    match obj.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(val) => {
            let int = val.as_i64().ok_or_else(|| {
                validation_err(format!(
                    "field '{location}.{key}' must be a positive integer or null"
                ))
            })?;
            let parsed = u64::try_from(int).map_err(|_| {
                validation_err(format!(
                    "field '{location}.{key}' must be a non-negative integer"
                ))
            })?;
            Ok(Some(parsed))
        }
    }
}

fn opt_workflow_templates(
    obj: &BTreeMap<String, JsonValue>,
    location: &str,
) -> Result<BTreeMap<AssetGenOperation, String>, AssetGenProfileError> {
    match obj.get("workflow_templates") {
        None | Some(JsonValue::Null) => Ok(BTreeMap::new()),
        Some(val) => {
            let map = val.as_object().ok_or_else(|| {
                validation_err(format!(
                    "field '{location}.workflow_templates' must be a JSON object or null"
                ))
            })?;
            let tpl_loc = format!("{location}.workflow_templates");
            let mut templates = BTreeMap::new();
            for (k, v) in map {
                if is_secret_field_name(k) {
                    return Err(AssetGenProfileError::SecretFieldRejected {
                        location: tpl_loc,
                        field: k.clone(),
                    });
                }
                let op = parse_operation(k).ok_or_else(|| AssetGenProfileError::UnknownField {
                    location: tpl_loc.clone(),
                    field: k.clone(),
                })?;
                let template = v.as_str().ok_or_else(|| {
                    validation_err(format!("field '{tpl_loc}.{k}' must be a JSON string"))
                })?;
                templates.insert(op, template.to_owned());
            }
            Ok(templates)
        }
    }
}

fn validate_required_http_endpoint(
    id: &str,
    endpoint: Option<&str>,
) -> Result<(), AssetGenProfileError> {
    let url = endpoint
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| validation_err(format!("provider '{id}' requires an http:// endpoint")))?;
    HttpUrl::parse(url, Some(id))
        .map(|_| ())
        .map_err(|err| validation_err(format!("provider '{id}' has invalid endpoint: {}", err.message)))
}

fn validate_required_program(
    id: &str,
    program: Option<&str>,
) -> Result<(), AssetGenProfileError> {
    let prog = program
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| validation_err(format!("provider '{id}' requires a program path/name")))?;
    if prog.chars().any(char::is_control) {
        return Err(validation_err(format!(
            "provider '{id}' program must not contain control characters"
        )));
    }
    Ok(())
}

fn reject_if_some<T>(
    id: &str,
    field: &str,
    value: Option<&T>,
) -> Result<(), AssetGenProfileError> {
    if value.is_some() {
        return Err(validation_err(format!(
            "provider '{id}' does not accept field '{field}'"
        )));
    }
    Ok(())
}

fn reject_if_non_empty(
    id: &str,
    field: &str,
    items: &[String],
) -> Result<(), AssetGenProfileError> {
    if !items.is_empty() {
        return Err(validation_err(format!(
            "provider '{id}' does not accept non-empty '{field}'"
        )));
    }
    Ok(())
}

fn reject_if_templates_non_empty(
    id: &str,
    templates: &BTreeMap<AssetGenOperation, String>,
) -> Result<(), AssetGenProfileError> {
    if !templates.is_empty() {
        return Err(validation_err(format!(
            "provider '{id}' does not accept workflow_templates"
        )));
    }
    Ok(())
}

fn ensure_non_symlink_dir(dir: &Path) -> Result<(), AssetGenProfileError> {
    let meta = fs::symlink_metadata(dir).map_err(|err| io_err(dir, err))?;
    if meta.file_type().is_symlink() {
        return Err(AssetGenProfileError::SymlinkRefused {
            path: dir.to_owned(),
        });
    }
    if !meta.is_dir() {
        return Err(AssetGenProfileError::Io {
            path: dir.to_owned(),
            message: "project path is not a directory".to_owned(),
        });
    }
    Ok(())
}

fn ensure_target_not_symlink_or_dir(path: &Path) -> Result<(), AssetGenProfileError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(AssetGenProfileError::SymlinkRefused {
                    path: path.to_owned(),
                });
            }
            if !meta.file_type().is_file() {
                return Err(AssetGenProfileError::NotARegularFile {
                    path: path.to_owned(),
                });
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io_err(path, err)),
    }
}

fn create_unique_temp_file(
    parent: &Path,
    target: &Path,
) -> Result<(PathBuf, fs::File), AssetGenProfileError> {
    let base_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(PROFILES_SIDECAR_FILENAME);
    let pid = std::process::id();

    for _ in 0..32 {
        let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{base_name}.tmp.{pid}.{seq}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(io_err(&candidate, err)),
        }
    }

    Err(AssetGenProfileError::Io {
        path: parent.to_owned(),
        message: "failed to allocate unique temporary profile file".to_owned(),
    })
}

fn validation_err(message: impl Into<String>) -> AssetGenProfileError {
    AssetGenProfileError::Validation {
        message: message.into(),
    }
}

fn io_err(path: &Path, err: io::Error) -> AssetGenProfileError {
    AssetGenProfileError::Io {
        path: path.to_owned(),
        message: err.to_string(),
    }
}
