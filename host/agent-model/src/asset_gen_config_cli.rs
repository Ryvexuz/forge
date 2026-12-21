//! CLI and environment loader for `forge-model` asset-generation provider configs.
//!
//! Parses the frozen IW4-A JSON config schema directly via [`agent_api::parse_json`] and
//! constructs an [`AssetGenRegistry`] using `agent_api::asset_gen::adapters::*` without
//! spawning any subprocesses or performing network I/O at load time.

// IW4-wire: delegate to agent_api::asset_gen::config::AssetGenConfig

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use agent_api::JsonValue;
use agent_api::asset_gen::adapters::{DEFAULT_OP_TIMEOUT_MS, HttpUrl};
use agent_api::asset_gen::{
    AssetGenOperation, AssetGenRegistry, ComfyUiAdapter, ComfyUiConfig,
    DeterministicMockProvider, DiffusersAdapter, DiffusersConfig, DiffusersTransport,
    FallbackPolicy, MockProviderConfig, OFFLINE_PROVIDER_ID, OfflineFallbackProvider,
    OnnxTrtAdapter, OnnxTrtConfig, OnnxTrtTransport,
};

/// Supported config schema version.
pub const ASSET_GEN_CONFIG_SCHEMA: u32 = 1;

/// Maximum accepted config file size in bytes (256 KiB).
pub const MAX_CONFIG_BYTES: usize = 256 * 1024;

/// Environment variable naming the JSON provider config file.
pub const ENV_ASSET_GEN_CONFIG: &str = "FORGE_ASSET_GEN_CONFIG";

/// Environment variable overriding the active provider ID after loading config.
pub const ENV_ASSET_GEN_PROVIDER: &str = "FORGE_ASSET_GEN_PROVIDER";

const TOP_LEVEL_FIELDS: &[&str] = &["schema", "active", "fallback", "providers"];
const PROVIDER_FIELDS: &[&str] = &[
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
const SECRET_FIELD_MARKERS: &[&str] = &[
    "api_key",
    "apikey",
    "secret",
    "token",
    "password",
    "passwd",
    "authorization",
    "bearer",
    "credential",
    "private_key",
];

/// Supported provider profile kinds in the frozen IW4-A schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "offline" => Ok(Self::Offline),
            "mock" => Ok(Self::Mock),
            "diffusers_http" => Ok(Self::DiffusersHttp),
            "diffusers_subprocess" => Ok(Self::DiffusersSubprocess),
            "onnx_trt_cli" => Ok(Self::OnnxTrtCli),
            "onnx_trt_http" => Ok(Self::OnnxTrtHttp),
            "comfyui" => Ok(Self::ComfyUi),
            other => Err(format!(
                "unknown provider kind `{other}` (expected offline, mock, diffusers_http, \
                 diffusers_subprocess, onnx_trt_cli, onnx_trt_http, or comfyui)"
            )),
        }
    }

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
}

/// One provider profile entry parsed from the asset-generation config file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderProfile {
    pub id: String,
    pub display_name: Option<String>,
    pub kind: ProfileKind,
    pub endpoint: Option<String>,
    pub program: Option<String>,
    pub args: Vec<String>,
    pub work_dir: Option<PathBuf>,
    pub timeout_ms: Option<u64>,
    pub workflow_templates: BTreeMap<AssetGenOperation, String>,
}

/// Parsed asset-generation configuration following the frozen IW4-A schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetGenConfig {
    pub schema: u32,
    pub active: Option<String>,
    pub fallback: FallbackPolicy,
    pub providers: Vec<ProviderProfile>,
}

impl AssetGenConfig {
    /// Parses and validates an asset-generation JSON config string (fail closed).
    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        if raw.len() > MAX_CONFIG_BYTES {
            return Err(format!(
                "asset-gen config exceeds maximum size of {MAX_CONFIG_BYTES} bytes"
            ));
        }
        let value = agent_api::parse_json(raw)
            .map_err(|e| format!("invalid asset-gen config JSON: {}", one_line(&e.to_string())))?;
        let map = value
            .as_object()
            .ok_or_else(|| "asset-gen config root must be a JSON object".to_owned())?;
        check_allowed_fields(map, TOP_LEVEL_FIELDS, "asset-gen config")?;

        let schema_val = map
            .get("schema")
            .ok_or_else(|| "asset-gen config missing required field `schema`".to_owned())?;
        let schema_i64 = schema_val
            .as_i64()
            .ok_or_else(|| "asset-gen config field `schema` must be an integer".to_owned())?;
        let schema = u32::try_from(schema_i64).map_err(|_| {
            format!("asset-gen config field `schema` out of range: {schema_i64}")
        })?;
        if schema != ASSET_GEN_CONFIG_SCHEMA {
            return Err(format!(
                "unsupported asset-gen config schema {schema} (expected {ASSET_GEN_CONFIG_SCHEMA})"
            ));
        }

        let active = opt_non_empty_str(map, "active", "asset-gen config")?;
        let fallback = match map.get("fallback") {
            None | Some(JsonValue::Null) => FallbackPolicy::FallbackToOffline,
            Some(v) => {
                let s = v.as_str().ok_or_else(|| {
                    "asset-gen config field `fallback` must be a string".to_owned()
                })?;
                parse_fallback_policy(s)?
            }
        };

        let providers_val = map
            .get("providers")
            .ok_or_else(|| "asset-gen config missing required field `providers`".to_owned())?;
        let providers_arr = providers_val
            .as_array()
            .ok_or_else(|| "asset-gen config field `providers` must be an array".to_owned())?;

        let mut providers = Vec::with_capacity(providers_arr.len());
        let mut seen_ids = BTreeSet::new();
        for (idx, item) in providers_arr.iter().enumerate() {
            let profile = parse_provider_profile(item, idx)?;
            if !seen_ids.insert(profile.id.clone()) {
                return Err(format!("duplicate provider id `{}`", profile.id));
            }
            providers.push(profile);
        }

        if let Some(ref active_id) = active
            && !seen_ids.contains(active_id)
        {
            return Err(format!(
                "active provider `{active_id}` is not listed in `providers`"
            ));
        }

        Ok(Self {
            schema,
            active,
            fallback,
            providers,
        })
    }

    /// Reads and validates a regular (non-symlink) config file capped at [`MAX_CONFIG_BYTES`].
    pub fn from_path(path: &Path) -> Result<Self, String> {
        let raw = read_regular_config_file(path)?;
        Self::from_json_str(&raw)
            .map_err(|e| format!("asset-gen config {}: {e}", path.display()))
    }

    /// Builds an [`AssetGenRegistry`] from this validated config without spawning processes.
    pub fn build_registry(&self) -> Result<AssetGenRegistry, String> {
        let mut registry = AssetGenRegistry::new();
        registry.set_fallback_policy(self.fallback);

        for p in &self.providers {
            let timeout_ms = p.timeout_ms.unwrap_or(DEFAULT_OP_TIMEOUT_MS);
            match p.kind {
                ProfileKind::Offline => {
                    registry.register(Box::new(OfflineFallbackProvider::new()));
                }
                ProfileKind::Mock => {
                    let mut cfg = MockProviderConfig {
                        provider_id: p.id.clone(),
                        ..Default::default()
                    };
                    if let Some(ref name) = p.display_name {
                        cfg.display_name = name.clone();
                    }
                    registry.register(Box::new(DeterministicMockProvider::new(cfg)));
                }
                ProfileKind::DiffusersHttp => {
                    let endpoint = p.endpoint.as_deref().ok_or_else(|| {
                        format!("provider `{}` requires `endpoint`", p.id)
                    })?;
                    let mut cfg = DiffusersConfig::http(&p.id, endpoint);
                    if let Some(ref name) = p.display_name {
                        cfg.display_name = name.clone();
                    }
                    cfg.transport = DiffusersTransport::Http {
                        base_url: endpoint.to_owned(),
                        timeout_ms,
                    };
                    registry.register(Box::new(DiffusersAdapter::new(cfg)));
                }
                ProfileKind::DiffusersSubprocess => {
                    let program = p.program.as_deref().ok_or_else(|| {
                        format!("provider `{}` requires `program`", p.id)
                    })?;
                    let mut cfg = DiffusersConfig::subprocess(&p.id, program, p.args.clone());
                    if let Some(ref name) = p.display_name {
                        cfg.display_name = name.clone();
                    }
                    cfg.transport = DiffusersTransport::Subprocess {
                        program: program.to_owned(),
                        args: p.args.clone(),
                        timeout_ms,
                    };
                    registry.register(Box::new(DiffusersAdapter::new(cfg)));
                }
                ProfileKind::OnnxTrtCli => {
                    let program = p.program.as_deref().ok_or_else(|| {
                        format!("provider `{}` requires `program`", p.id)
                    })?;
                    let mut cfg = OnnxTrtConfig::cli(&p.id, program, p.args.clone());
                    if let Some(ref name) = p.display_name {
                        cfg.display_name = name.clone();
                    }
                    cfg.transport = OnnxTrtTransport::Cli {
                        binary: program.to_owned(),
                        base_args: p.args.clone(),
                        work_dir: p.work_dir.clone(),
                        timeout_ms,
                    };
                    registry.register(Box::new(OnnxTrtAdapter::new(cfg)));
                }
                ProfileKind::OnnxTrtHttp => {
                    let endpoint = p.endpoint.as_deref().ok_or_else(|| {
                        format!("provider `{}` requires `endpoint`", p.id)
                    })?;
                    let mut cfg = OnnxTrtConfig::http(&p.id, endpoint);
                    if let Some(ref name) = p.display_name {
                        cfg.display_name = name.clone();
                    }
                    cfg.transport = OnnxTrtTransport::Http {
                        base_url: endpoint.to_owned(),
                        timeout_ms,
                    };
                    registry.register(Box::new(OnnxTrtAdapter::new(cfg)));
                }
                ProfileKind::ComfyUi => {
                    let endpoint = p.endpoint.as_deref().ok_or_else(|| {
                        format!("provider `{}` requires `endpoint`", p.id)
                    })?;
                    let mut cfg = ComfyUiConfig::new(&p.id, endpoint);
                    if let Some(ref name) = p.display_name {
                        cfg.display_name = name.clone();
                    }
                    cfg.timeout_ms = timeout_ms;
                    cfg.workflow_templates = p.workflow_templates.clone();
                    registry.register(Box::new(ComfyUiAdapter::new(cfg)));
                }
            }
        }

        if let Some(ref active_id) = self.active {
            registry
                .set_active(active_id.as_str())
                .map_err(|e| one_line(&e.message))?;
        }
        Ok(registry)
    }
}

/// Resolves the [`AssetGenRegistry`] using process environment variables.
///
/// Precedence: `cli_config_path` (`--asset-gen-config`) > `FORGE_ASSET_GEN_CONFIG` >
/// [`AssetGenRegistry::with_offline_default`]. If `FORGE_ASSET_GEN_PROVIDER` is set to a
/// non-empty value, it overrides the active provider ID.
pub fn resolve_registry(cli_config_path: Option<&Path>) -> Result<AssetGenRegistry, String> {
    resolve_registry_with_env(cli_config_path, |name| std::env::var(name).ok())
}

/// Resolves the [`AssetGenRegistry`] using an injected environment lookup closure.
pub fn resolve_registry_with_env<F>(
    cli_config_path: Option<&Path>,
    env: F,
) -> Result<AssetGenRegistry, String>
where
    F: Fn(&str) -> Option<String>,
{
    let env_config = env(ENV_ASSET_GEN_CONFIG).filter(|s| !s.trim().is_empty());
    let mut registry = match (cli_config_path, env_config.as_deref()) {
        (Some(path), _) => AssetGenConfig::from_path(path)?.build_registry()?,
        (None, Some(path_str)) => AssetGenConfig::from_path(Path::new(path_str))?.build_registry()?,
        (None, None) => AssetGenRegistry::with_offline_default(),
    };

    if let Some(provider_override) = env(ENV_ASSET_GEN_PROVIDER) {
        let trimmed = provider_override.trim();
        if !trimmed.is_empty() {
            registry.set_active(trimmed).map_err(|e| {
                format!(
                    "{ENV_ASSET_GEN_PROVIDER}=`{trimmed}` failed: {}",
                    one_line(&e.message)
                )
            })?;
        }
    }

    Ok(registry)
}

fn read_regular_config_file(path: &Path) -> Result<String, String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("cannot read asset-gen config {}: {}", path.display(), one_line(&e.to_string())))?;
    if meta.file_type().is_symlink() {
        return Err(format!(
            "asset-gen config {} must be a regular file, not a symlink",
            path.display()
        ));
    }
    if !meta.is_file() {
        return Err(format!(
            "asset-gen config {} must be a regular file",
            path.display()
        ));
    }
    if meta.len() > MAX_CONFIG_BYTES as u64 {
        return Err(format!(
            "asset-gen config {} exceeds maximum size of {MAX_CONFIG_BYTES} bytes (got {} bytes)",
            path.display(),
            meta.len()
        ));
    }

    let file = File::open(path)
        .map_err(|e| format!("cannot open asset-gen config {}: {}", path.display(), one_line(&e.to_string())))?;
    let open_meta = file
        .metadata()
        .map_err(|e| format!("cannot stat asset-gen config {}: {}", path.display(), one_line(&e.to_string())))?;
    if !open_meta.is_file() {
        return Err(format!(
            "asset-gen config {} must be a regular file",
            path.display()
        ));
    }

    let mut bytes = Vec::with_capacity(open_meta.len() as usize);
    file.take(MAX_CONFIG_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read asset-gen config {}: {}", path.display(), one_line(&e.to_string())))?;
    if bytes.len() > MAX_CONFIG_BYTES {
        return Err(format!(
            "asset-gen config {} exceeds maximum size of {MAX_CONFIG_BYTES} bytes",
            path.display()
        ));
    }

    String::from_utf8(bytes).map_err(|_| {
        format!(
            "asset-gen config {} is not valid UTF-8",
            path.display()
        )
    })
}

fn is_secret_field_name(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SECRET_FIELD_MARKERS.iter().any(|m| lower.contains(m))
}

fn check_allowed_fields(
    map: &BTreeMap<String, JsonValue>,
    allowed: &[&str],
    context: &str,
) -> Result<(), String> {
    for key in map.keys() {
        if is_secret_field_name(key) {
            return Err(format!(
                "{context} forbids secret/credential field `{key}`"
            ));
        }
        if !allowed.contains(&key.as_str()) {
            return Err(format!(
                "{context} contains unknown field `{key}` (allowed: {})",
                allowed.join(", ")
            ));
        }
    }
    Ok(())
}

fn parse_fallback_policy(raw: &str) -> Result<FallbackPolicy, String> {
    match raw {
        "strict" => Ok(FallbackPolicy::Strict),
        "fallback_to_offline" => Ok(FallbackPolicy::FallbackToOffline),
        "fallback_to_first_healthy" => Ok(FallbackPolicy::FallbackToFirstHealthy),
        other => Err(format!(
            "unknown fallback policy `{other}` (expected strict, fallback_to_offline, \
             or fallback_to_first_healthy)"
        )),
    }
}

fn parse_operation_key(raw: &str) -> Result<AssetGenOperation, String> {
    match raw {
        "generate_image" => Ok(AssetGenOperation::GenerateImage),
        "edit_image" => Ok(AssetGenOperation::EditImage),
        "image_to_3d" => Ok(AssetGenOperation::ImageTo3d),
        "remove_bg" => Ok(AssetGenOperation::RemoveBg),
        other => Err(format!(
            "unknown workflow_templates operation `{other}` (expected generate_image, edit_image, \
             image_to_3d, or remove_bg)"
        )),
    }
}

fn opt_non_empty_str(
    map: &BTreeMap<String, JsonValue>,
    field: &str,
    context: &str,
) -> Result<Option<String>, String> {
    match map.get(field) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(v) => {
            let s = v
                .as_str()
                .ok_or_else(|| format!("{context} field `{field}` must be a string"))?;
            if s.trim().is_empty() {
                return Err(format!("{context} field `{field}` must not be empty"));
            }
            Ok(Some(s.to_owned()))
        }
    }
}

fn parse_provider_profile(value: &JsonValue, index: usize) -> Result<ProviderProfile, String> {
    let context = format!("providers[{index}]");
    let map = value
        .as_object()
        .ok_or_else(|| format!("{context} must be a JSON object"))?;
    check_allowed_fields(map, PROVIDER_FIELDS, &context)?;

    let id = opt_non_empty_str(map, "id", &context)?
        .ok_or_else(|| format!("{context} missing required field `id`"))?;
    if id.chars().any(char::is_whitespace) || id.chars().any(char::is_control) {
        return Err(format!(
            "{context} field `id` must not contain whitespace or control characters"
        ));
    }

    let kind_raw = opt_non_empty_str(map, "kind", &context)?
        .ok_or_else(|| format!("provider `{id}` missing required field `kind`"))?;
    let kind = ProfileKind::parse(&kind_raw)
        .map_err(|e| format!("provider `{id}`: {e}"))?;

    let display_name = opt_non_empty_str(map, "display_name", &format!("provider `{id}`"))?;
    let endpoint = opt_non_empty_str(map, "endpoint", &format!("provider `{id}`"))?;
    let program = opt_non_empty_str(map, "program", &format!("provider `{id}`"))?;
    let work_dir =
        opt_non_empty_str(map, "work_dir", &format!("provider `{id}`"))?.map(PathBuf::from);

    let args = match map.get("args") {
        None | Some(JsonValue::Null) => Vec::new(),
        Some(v) => {
            let arr = v
                .as_array()
                .ok_or_else(|| format!("provider `{id}` field `args` must be an array of strings"))?;
            let mut out = Vec::with_capacity(arr.len());
            for (arg_idx, item) in arr.iter().enumerate() {
                let s = item.as_str().ok_or_else(|| {
                    format!("provider `{id}` field `args[{arg_idx}]` must be a string")
                })?;
                out.push(s.to_owned());
            }
            out
        }
    };

    let timeout_ms = match map.get("timeout_ms") {
        None | Some(JsonValue::Null) => None,
        Some(v) => {
            let n = v.as_u64().ok_or_else(|| {
                format!("provider `{id}` field `timeout_ms` must be a positive integer")
            })?;
            if n == 0 {
                return Err(format!(
                    "provider `{id}` field `timeout_ms` must be greater than zero"
                ));
            }
            Some(n)
        }
    };

    let mut workflow_templates = BTreeMap::new();
    if let Some(tpl_val) = map.get("workflow_templates")
        && !matches!(tpl_val, JsonValue::Null)
    {
        let tpl_map = tpl_val.as_object().ok_or_else(|| {
            format!("provider `{id}` field `workflow_templates` must be an object")
        })?;
        for (op_key, tpl) in tpl_map {
            if is_secret_field_name(op_key) {
                return Err(format!(
                    "provider `{id}` workflow_templates forbids secret/credential field `{op_key}`"
                ));
            }
            let op = parse_operation_key(op_key)
                .map_err(|e| format!("provider `{id}`: {e}"))?;
            let tpl_str = tpl.as_str().ok_or_else(|| {
                format!("provider `{id}` workflow_templates.`{op_key}` must be a string")
            })?;
            if tpl_str.trim().is_empty() {
                return Err(format!(
                    "provider `{id}` workflow_templates.`{op_key}` must not be empty"
                ));
            }
            workflow_templates.insert(op, tpl_str.to_owned());
        }
    }

    validate_profile_transport(
        &id,
        kind,
        endpoint.as_deref(),
        program.as_deref(),
    )?;

    Ok(ProviderProfile {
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

fn validate_profile_transport(
    id: &str,
    kind: ProfileKind,
    endpoint: Option<&str>,
    program: Option<&str>,
) -> Result<(), String> {
    match kind {
        ProfileKind::Offline => {
            if id != OFFLINE_PROVIDER_ID {
                return Err(format!(
                    "provider `{id}` with kind `offline` must use id `{OFFLINE_PROVIDER_ID}`"
                ));
            }
        }
        ProfileKind::Mock => {}
        ProfileKind::DiffusersHttp | ProfileKind::OnnxTrtHttp | ProfileKind::ComfyUi => {
            let url = endpoint.ok_or_else(|| {
                format!(
                    "provider `{id}` with kind `{}` requires `endpoint`",
                    kind.as_str()
                )
            })?;
            HttpUrl::parse(url, Some(id))
                .map_err(|e| format!("provider `{id}` invalid endpoint: {}", one_line(&e.message)))?;
        }
        ProfileKind::DiffusersSubprocess | ProfileKind::OnnxTrtCli => {
            if program.is_none() {
                return Err(format!(
                    "provider `{id}` with kind `{}` requires `program`",
                    kind.as_str()
                ));
            }
        }
    }
    Ok(())
}

fn one_line(msg: &str) -> String {
    msg.replace(['\r', '\n'], " ")
}
