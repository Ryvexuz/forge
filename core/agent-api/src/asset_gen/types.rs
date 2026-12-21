//! Core types, request validation, job states, artifacts, and errors for asset generation.

use std::collections::BTreeMap;
use std::fmt;

use crate::json::JsonValue;

/// Computes the lowercase hexadecimal SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    asset_db::sha256_hex(bytes)
}

fn u64_to_json(value: u64) -> JsonValue {
    i64::try_from(value)
        .map(JsonValue::Int)
        .unwrap_or_else(|_| JsonValue::String(value.to_string()))
}

fn opt_u64_to_json(value: Option<u64>) -> JsonValue {
    value.map_or(JsonValue::Null, u64_to_json)
}

fn opt_u32_to_json(value: Option<u32>) -> JsonValue {
    value.map_or(JsonValue::Null, |n| JsonValue::Int(i64::from(n)))
}

fn usize_to_json(value: usize) -> JsonValue {
    i64::try_from(value)
        .map(JsonValue::Int)
        .unwrap_or_else(|_| JsonValue::String(value.to_string()))
}

fn opt_str_to_json(value: Option<&str>) -> JsonValue {
    value.map_or(JsonValue::Null, |s| JsonValue::String(s.to_owned()))
}

fn str_slice_to_json(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().cloned().map(JsonValue::String).collect())
}

fn str_map_to_json(map: &BTreeMap<String, String>) -> JsonValue {
    let mut obj = BTreeMap::new();
    for (k, v) in map {
        obj.insert(k.clone(), JsonValue::String(v.clone()));
    }
    JsonValue::Object(obj)
}

fn artifacts_to_json(items: &[AssetGenArtifact]) -> JsonValue {
    JsonValue::Array(items.iter().map(AssetGenArtifact::to_json).collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AssetGenOperation {
    GenerateImage,
    EditImage,
    ImageTo3d,
    RemoveBg,
}

impl AssetGenOperation {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::GenerateImage => "generate_image",
            Self::EditImage => "edit_image",
            Self::ImageTo3d => "image_to_3d",
            Self::RemoveBg => "remove_bg",
        }
    }
}

impl fmt::Display for AssetGenOperation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AssetGenCapabilities {
    pub generate_image: bool,
    pub edit_image: bool,
    pub image_to_3d: bool,
    pub remove_bg: bool,
    pub async_jobs: bool,
    pub cancellation: bool,
    pub max_resolution: [u32; 2],
    pub supported_image_formats: Vec<String>,
    pub supported_mesh_formats: Vec<String>,
}

impl AssetGenCapabilities {
    pub fn supports(&self, op: AssetGenOperation) -> bool {
        match op {
            AssetGenOperation::GenerateImage => self.generate_image,
            AssetGenOperation::EditImage => self.edit_image,
            AssetGenOperation::ImageTo3d => self.image_to_3d,
            AssetGenOperation::RemoveBg => self.remove_bg,
        }
    }

    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("generate_image".into(), JsonValue::Bool(self.generate_image));
        map.insert("edit_image".into(), JsonValue::Bool(self.edit_image));
        map.insert("image_to_3d".into(), JsonValue::Bool(self.image_to_3d));
        map.insert("remove_bg".into(), JsonValue::Bool(self.remove_bg));
        map.insert("async_jobs".into(), JsonValue::Bool(self.async_jobs));
        map.insert("cancellation".into(), JsonValue::Bool(self.cancellation));
        map.insert(
            "max_resolution".into(),
            JsonValue::Array(vec![
                JsonValue::Int(i64::from(self.max_resolution[0])),
                JsonValue::Int(i64::from(self.max_resolution[1])),
            ]),
        );
        map.insert(
            "supported_image_formats".into(),
            str_slice_to_json(&self.supported_image_formats),
        );
        map.insert(
            "supported_mesh_formats".into(),
            str_slice_to_json(&self.supported_mesh_formats),
        );
        JsonValue::Object(map)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetGenProviderInfo {
    pub id: String,
    pub display_name: String,
    pub kind: String,
    pub endpoint: Option<String>,
    pub capabilities: AssetGenCapabilities,
}

impl AssetGenProviderInfo {
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("id".into(), JsonValue::String(self.id.clone()));
        map.insert(
            "display_name".into(),
            JsonValue::String(self.display_name.clone()),
        );
        map.insert("kind".into(), JsonValue::String(self.kind.clone()));
        map.insert(
            "endpoint".into(),
            opt_str_to_json(self.endpoint.as_deref()),
        );
        map.insert("capabilities".into(), self.capabilities.to_json());
        JsonValue::Object(map)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AssetGenHealthState {
    Healthy,
    Degraded,
    Offline,
}

impl AssetGenHealthState {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Degraded => "degraded",
            Self::Offline => "offline",
        }
    }
}

impl fmt::Display for AssetGenHealthState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetGenHealth {
    pub provider_id: String,
    pub state: AssetGenHealthState,
    pub latency_ms: Option<u64>,
    pub message: String,
    pub active_jobs: usize,
}

impl AssetGenHealth {
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "provider_id".into(),
            JsonValue::String(self.provider_id.clone()),
        );
        map.insert(
            "state".into(),
            JsonValue::String(self.state.as_str().to_owned()),
        );
        map.insert("latency_ms".into(), opt_u64_to_json(self.latency_ms));
        map.insert("message".into(), JsonValue::String(self.message.clone()));
        map.insert("active_jobs".into(), usize_to_json(self.active_jobs));
        JsonValue::Object(map)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssetGenJobId(pub String);

impl fmt::Display for AssetGenJobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for AssetGenJobId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<String> for AssetGenJobId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for AssetGenJobId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AssetGenJobState {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl AssetGenJobState {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub const fn is_terminal(&self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

impl fmt::Display for AssetGenJobState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AssetGenArtifactKind {
    ImagePng,
    ImageRgba,
    MeshGlb,
    MeshObj,
    MaskPng,
    MetadataJson,
}

impl AssetGenArtifactKind {
    /// Every artifact kind, in declaration order.
    pub const ALL: [Self; 6] = [
        Self::ImagePng,
        Self::ImageRgba,
        Self::MeshGlb,
        Self::MeshObj,
        Self::MaskPng,
        Self::MetadataJson,
    ];

    /// Inverse of [`Self::as_str`]: parses the canonical snake_case kind name (e.g. from the
    /// `kind` field of [`AssetGenArtifact::to_json`]). Aliases are not accepted.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == name)
    }

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::ImagePng => "image_png",
            Self::ImageRgba => "image_rgba",
            Self::MeshGlb => "mesh_glb",
            Self::MeshObj => "mesh_obj",
            Self::MaskPng => "mask_png",
            Self::MetadataJson => "metadata_json",
        }
    }
}

impl fmt::Display for AssetGenArtifactKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetGenArtifact {
    pub id: String,
    pub kind: AssetGenArtifactKind,
    pub mime_type: String,
    pub filename: String,
    pub bytes: Vec<u8>,
    pub sha256_hex: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub metadata: BTreeMap<String, String>,
}

impl AssetGenArtifact {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: impl Into<String>,
        kind: AssetGenArtifactKind,
        mime_type: impl Into<String>,
        filename: impl Into<String>,
        bytes: Vec<u8>,
        width: Option<u32>,
        height: Option<u32>,
        metadata: BTreeMap<String, String>,
    ) -> Self {
        let digest = sha256_hex(&bytes);
        Self {
            id: id.into(),
            kind,
            mime_type: mime_type.into(),
            filename: filename.into(),
            bytes,
            sha256_hex: digest,
            width,
            height,
            metadata,
        }
    }

    /// Serializes artifact metadata without including raw payload `bytes`.
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("id".into(), JsonValue::String(self.id.clone()));
        map.insert(
            "kind".into(),
            JsonValue::String(self.kind.as_str().to_owned()),
        );
        map.insert(
            "mime_type".into(),
            JsonValue::String(self.mime_type.clone()),
        );
        map.insert("filename".into(), JsonValue::String(self.filename.clone()));
        map.insert("byte_len".into(), usize_to_json(self.bytes.len()));
        map.insert(
            "sha256_hex".into(),
            JsonValue::String(self.sha256_hex.clone()),
        );
        map.insert("width".into(), opt_u32_to_json(self.width));
        map.insert("height".into(), opt_u32_to_json(self.height));
        map.insert("metadata".into(), str_map_to_json(&self.metadata));
        JsonValue::Object(map)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GenerateImageRequest {
    pub prompt: String,
    pub negative_prompt: Option<String>,
    pub width: u32,
    pub height: u32,
    pub seed: Option<u64>,
    pub steps: Option<u32>,
    pub guidance_scale: Option<f32>,
    pub format: String,
    pub extra: BTreeMap<String, String>,
}

impl Default for GenerateImageRequest {
    fn default() -> Self {
        Self {
            prompt: String::new(),
            negative_prompt: None,
            width: 0,
            height: 0,
            seed: None,
            steps: None,
            guidance_scale: None,
            format: "png".to_owned(),
            extra: BTreeMap::new(),
        }
    }
}

impl GenerateImageRequest {
    pub fn validate(&self) -> Result<(), AssetGenError> {
        if self.prompt.trim().is_empty() {
            return Err(AssetGenError::invalid_request("prompt must not be blank"));
        }
        if self.width == 0 || self.height == 0 {
            return Err(AssetGenError::invalid_request(
                "width and height must be greater than zero",
            ));
        }
        if self.steps == Some(0) {
            return Err(AssetGenError::invalid_request(
                "steps must be greater than zero",
            ));
        }
        if let Some(guidance) = self.guidance_scale
            && (!guidance.is_finite() || guidance < 0.0)
        {
            return Err(AssetGenError::invalid_request(
                "guidance_scale must be finite and non-negative",
            ));
        }
        if self.format.trim().is_empty() {
            return Err(AssetGenError::invalid_request("format must not be blank"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EditImageRequest {
    pub source_image: Vec<u8>,
    pub mask_image: Option<Vec<u8>>,
    pub prompt: String,
    pub strength: f32,
    pub seed: Option<u64>,
    pub steps: Option<u32>,
    pub format: String,
    pub extra: BTreeMap<String, String>,
}

impl Default for EditImageRequest {
    fn default() -> Self {
        Self {
            source_image: Vec::new(),
            mask_image: None,
            prompt: String::new(),
            strength: 0.75,
            seed: None,
            steps: None,
            format: "png".to_owned(),
            extra: BTreeMap::new(),
        }
    }
}

impl EditImageRequest {
    pub fn validate(&self) -> Result<(), AssetGenError> {
        if self.source_image.is_empty() {
            return Err(AssetGenError::invalid_request(
                "source_image must not be empty",
            ));
        }
        if let Some(mask) = &self.mask_image
            && mask.is_empty()
        {
            return Err(AssetGenError::invalid_request(
                "mask_image must not be empty when provided",
            ));
        }
        if self.prompt.trim().is_empty() {
            return Err(AssetGenError::invalid_request("prompt must not be blank"));
        }
        if !self.strength.is_finite() || !(0.0..=1.0).contains(&self.strength) {
            return Err(AssetGenError::invalid_request(
                "strength must be finite and within 0.0..=1.0",
            ));
        }
        if self.steps == Some(0) {
            return Err(AssetGenError::invalid_request(
                "steps must be greater than zero",
            ));
        }
        if self.format.trim().is_empty() {
            return Err(AssetGenError::invalid_request("format must not be blank"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImageTo3dRequest {
    pub source_image: Vec<u8>,
    pub prompt: Option<String>,
    pub target_polycount: Option<u32>,
    pub seed: Option<u64>,
    pub mesh_format: String,
    pub generate_textures: bool,
    pub extra: BTreeMap<String, String>,
}

impl Default for ImageTo3dRequest {
    fn default() -> Self {
        Self {
            source_image: Vec::new(),
            prompt: None,
            target_polycount: None,
            seed: None,
            mesh_format: "glb".to_owned(),
            generate_textures: true,
            extra: BTreeMap::new(),
        }
    }
}

impl ImageTo3dRequest {
    pub fn validate(&self) -> Result<(), AssetGenError> {
        if self.source_image.is_empty() {
            return Err(AssetGenError::invalid_request(
                "source_image must not be empty",
            ));
        }
        if self.target_polycount == Some(0) {
            return Err(AssetGenError::invalid_request(
                "target_polycount must be greater than zero",
            ));
        }
        if self.mesh_format.trim().is_empty() {
            return Err(AssetGenError::invalid_request(
                "mesh_format must not be blank",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RemoveBgRequest {
    pub source_image: Vec<u8>,
    pub alpha_matting: bool,
    pub format: String,
    pub extra: BTreeMap<String, String>,
}

impl Default for RemoveBgRequest {
    fn default() -> Self {
        Self {
            source_image: Vec::new(),
            alpha_matting: false,
            format: "png".to_owned(),
            extra: BTreeMap::new(),
        }
    }
}

impl RemoveBgRequest {
    pub fn validate(&self) -> Result<(), AssetGenError> {
        if self.source_image.is_empty() {
            return Err(AssetGenError::invalid_request(
                "source_image must not be empty",
            ));
        }
        if self.format.trim().is_empty() {
            return Err(AssetGenError::invalid_request("format must not be blank"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AssetGenJobStatus {
    pub job_id: AssetGenJobId,
    pub provider_id: String,
    pub operation: AssetGenOperation,
    pub state: AssetGenJobState,
    pub progress: f32,
    pub message: String,
    pub artifacts: Vec<AssetGenArtifact>,
    pub error: Option<AssetGenError>,
}

impl AssetGenJobStatus {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        job_id: AssetGenJobId,
        provider_id: impl Into<String>,
        operation: AssetGenOperation,
        state: AssetGenJobState,
        progress: f32,
        message: impl Into<String>,
        artifacts: Vec<AssetGenArtifact>,
        error: Option<AssetGenError>,
    ) -> Self {
        let clamped_progress = if progress.is_nan() {
            0.0
        } else {
            progress.clamp(0.0, 1.0)
        };
        Self {
            job_id,
            provider_id: provider_id.into(),
            operation,
            state,
            progress: clamped_progress,
            message: message.into(),
            artifacts,
            error,
        }
    }

    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("job_id".into(), JsonValue::String(self.job_id.0.clone()));
        map.insert(
            "provider_id".into(),
            JsonValue::String(self.provider_id.clone()),
        );
        map.insert(
            "operation".into(),
            JsonValue::String(self.operation.as_str().to_owned()),
        );
        map.insert(
            "state".into(),
            JsonValue::String(self.state.as_str().to_owned()),
        );
        map.insert("progress".into(), JsonValue::Float(f64::from(self.progress)));
        map.insert("message".into(), JsonValue::String(self.message.clone()));
        map.insert("artifacts".into(), artifacts_to_json(&self.artifacts));
        map.insert(
            "error".into(),
            self.error
                .as_ref()
                .map_or(JsonValue::Null, AssetGenError::to_json),
        );
        JsonValue::Object(map)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AssetGenResponse {
    pub job_id: AssetGenJobId,
    pub provider_id: String,
    pub operation: AssetGenOperation,
    pub state: AssetGenJobState,
    pub artifacts: Vec<AssetGenArtifact>,
    pub seed_used: Option<u64>,
    pub warnings: Vec<String>,
}

impl AssetGenResponse {
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("job_id".into(), JsonValue::String(self.job_id.0.clone()));
        map.insert(
            "provider_id".into(),
            JsonValue::String(self.provider_id.clone()),
        );
        map.insert(
            "operation".into(),
            JsonValue::String(self.operation.as_str().to_owned()),
        );
        map.insert(
            "state".into(),
            JsonValue::String(self.state.as_str().to_owned()),
        );
        map.insert("artifacts".into(), artifacts_to_json(&self.artifacts));
        map.insert("seed_used".into(), opt_u64_to_json(self.seed_used));
        map.insert("warnings".into(), str_slice_to_json(&self.warnings));
        JsonValue::Object(map)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AssetGenErrorKind {
    Offline,
    InvalidRequest,
    UnsupportedOperation,
    JobNotFound,
    Cancelled,
    Timeout,
    Transport,
    BackendFailure,
    ProviderNotFound,
}

impl AssetGenErrorKind {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Offline => "offline",
            Self::InvalidRequest => "invalid_request",
            Self::UnsupportedOperation => "unsupported_operation",
            Self::JobNotFound => "job_not_found",
            Self::Cancelled => "cancelled",
            Self::Timeout => "timeout",
            Self::Transport => "transport",
            Self::BackendFailure => "backend_failure",
            Self::ProviderNotFound => "provider_not_found",
        }
    }
}

impl fmt::Display for AssetGenErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetGenError {
    pub kind: AssetGenErrorKind,
    pub provider_id: Option<String>,
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

impl AssetGenError {
    pub fn new(
        kind: AssetGenErrorKind,
        provider_id: Option<impl Into<String>>,
        code: impl Into<String>,
        message: impl Into<String>,
        retryable: bool,
    ) -> Self {
        Self {
            kind,
            provider_id: provider_id.map(Into::into),
            code: code.into(),
            message: message.into(),
            retryable,
        }
    }

    pub fn offline(provider_id: Option<impl Into<String>>, message: impl Into<String>) -> Self {
        Self::new(
            AssetGenErrorKind::Offline,
            provider_id,
            "offline",
            message,
            true,
        )
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self {
            kind: AssetGenErrorKind::InvalidRequest,
            provider_id: None,
            code: "invalid_request".to_owned(),
            message: message.into(),
            retryable: false,
        }
    }

    pub fn unsupported(provider_id: Option<impl Into<String>>, op: AssetGenOperation) -> Self {
        let provider_id = provider_id.map(Into::into);
        let message = match &provider_id {
            Some(id) => format!("provider '{id}' does not support operation '{op}'"),
            None => format!("unsupported operation '{op}'"),
        };
        Self {
            kind: AssetGenErrorKind::UnsupportedOperation,
            provider_id,
            code: "unsupported_operation".to_owned(),
            message,
            retryable: false,
        }
    }

    pub fn job_not_found(provider_id: Option<impl Into<String>>, job_id: &AssetGenJobId) -> Self {
        let provider_id = provider_id.map(Into::into);
        let message = match &provider_id {
            Some(id) => format!("job '{job_id}' not found on provider '{id}'"),
            None => format!("job '{job_id}' not found"),
        };
        Self {
            kind: AssetGenErrorKind::JobNotFound,
            provider_id,
            code: "job_not_found".to_owned(),
            message,
            retryable: false,
        }
    }

    pub fn cancelled(provider_id: Option<impl Into<String>>, job_id: &AssetGenJobId) -> Self {
        let provider_id = provider_id.map(Into::into);
        let message = match &provider_id {
            Some(id) => format!("job '{job_id}' was cancelled on provider '{id}'"),
            None => format!("job '{job_id}' was cancelled"),
        };
        Self {
            kind: AssetGenErrorKind::Cancelled,
            provider_id,
            code: "cancelled".to_owned(),
            message,
            retryable: false,
        }
    }

    pub fn timeout(provider_id: Option<impl Into<String>>, message: impl Into<String>) -> Self {
        Self::new(
            AssetGenErrorKind::Timeout,
            provider_id,
            "timeout",
            message,
            true,
        )
    }

    pub fn transport(provider_id: Option<impl Into<String>>, message: impl Into<String>) -> Self {
        Self::new(
            AssetGenErrorKind::Transport,
            provider_id,
            "transport",
            message,
            true,
        )
    }

    pub fn backend_failure(
        provider_id: Option<impl Into<String>>,
        code: impl Into<String>,
        message: impl Into<String>,
        retryable: bool,
    ) -> Self {
        Self::new(
            AssetGenErrorKind::BackendFailure,
            provider_id,
            code,
            message,
            retryable,
        )
    }

    pub fn provider_not_found(provider_id: impl Into<String>) -> Self {
        let id = provider_id.into();
        let message = format!("asset generation provider '{id}' not found");
        Self {
            kind: AssetGenErrorKind::ProviderNotFound,
            provider_id: Some(id),
            code: "provider_not_found".to_owned(),
            message,
            retryable: false,
        }
    }

    pub const fn is_fallback_eligible(&self) -> bool {
        matches!(
            self.kind,
            AssetGenErrorKind::Offline | AssetGenErrorKind::Transport | AssetGenErrorKind::Timeout
        )
    }

    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "kind".into(),
            JsonValue::String(self.kind.as_str().to_owned()),
        );
        map.insert(
            "provider_id".into(),
            opt_str_to_json(self.provider_id.as_deref()),
        );
        map.insert("code".into(), JsonValue::String(self.code.clone()));
        map.insert("message".into(), JsonValue::String(self.message.clone()));
        map.insert("retryable".into(), JsonValue::Bool(self.retryable));
        JsonValue::Object(map)
    }
}

impl fmt::Display for AssetGenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.provider_id {
            Some(id) => write!(f, "{} (provider={id}, code={}): {}", self.kind, self.code, self.message),
            None => write!(f, "{} (code={}): {}", self.kind, self.code, self.message),
        }
    }
}

impl std::error::Error for AssetGenError {}
