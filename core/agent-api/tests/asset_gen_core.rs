use std::collections::BTreeMap;
use std::sync::Arc;
use std::thread;

use agent_api::asset_gen::{
    AssetGenArtifact, AssetGenArtifactKind, AssetGenCapabilities, AssetGenError,
    AssetGenErrorKind, AssetGenHealth, AssetGenHealthState, AssetGenJobId, AssetGenJobState,
    AssetGenJobStatus, AssetGenOperation, AssetGenProvider, AssetGenProviderInfo,
    AssetGenRegistry, AssetGenResponse, DeterministicMockProvider, EditImageRequest,
    FallbackPolicy, GenerateImageRequest, ImageTo3dRequest, MockProviderConfig,
    OfflineFallbackProvider, RemoveBgRequest, OFFLINE_PROVIDER_ID, sha256_hex,
};
use agent_api::json::{JsonValue, parse_json, to_json_canonical};

const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

fn valid_generate_req(prompt: &str) -> GenerateImageRequest {
    GenerateImageRequest {
        prompt: prompt.to_string(),
        width: 64,
        height: 64,
        seed: Some(7),
        steps: Some(4),
        guidance_scale: Some(7.5),
        ..Default::default()
    }
}

fn valid_edit_req(prompt: &str) -> EditImageRequest {
    EditImageRequest {
        source_image: vec![1, 2, 3, 4],
        mask_image: Some(vec![255, 0, 255, 0]),
        prompt: prompt.to_string(),
        strength: 0.5,
        seed: Some(11),
        steps: Some(4),
        ..Default::default()
    }
}

fn valid_image_to_3d_req() -> ImageTo3dRequest {
    ImageTo3dRequest {
        source_image: vec![9, 8, 7, 6],
        prompt: Some("low-poly crate".to_string()),
        target_polycount: Some(256),
        seed: Some(13),
        ..Default::default()
    }
}

fn valid_remove_bg_req() -> RemoveBgRequest {
    RemoveBgRequest {
        source_image: vec![5, 4, 3, 2],
        alpha_matting: true,
        ..Default::default()
    }
}

fn mock_with_id(id: &str) -> DeterministicMockProvider {
    DeterministicMockProvider::new(MockProviderConfig {
        provider_id: id.to_string(),
        display_name: format!("Mock {id}"),
        ..Default::default()
    })
}

struct IncapableProvider {
    id: String,
}

impl IncapableProvider {
    fn new(id: &str) -> Self {
        Self { id: id.to_string() }
    }
}

impl AssetGenProvider for IncapableProvider {
    fn info(&self) -> AssetGenProviderInfo {
        AssetGenProviderInfo {
            id: self.id.clone(),
            display_name: format!("Incapable {}", self.id),
            kind: "test_incapable".to_string(),
            endpoint: None,
            capabilities: AssetGenCapabilities::default(),
        }
    }

    fn health_check(&self) -> AssetGenHealth {
        AssetGenHealth {
            provider_id: self.id.clone(),
            state: AssetGenHealthState::Healthy,
            latency_ms: Some(1),
            message: "healthy but supports no operations".to_string(),
            active_jobs: 0,
        }
    }

    fn generate_image(
        &self,
        req: &GenerateImageRequest,
    ) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        Err(AssetGenError::unsupported(
            Some(&self.id),
            AssetGenOperation::GenerateImage,
        ))
    }

    fn edit_image(&self, req: &EditImageRequest) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        Err(AssetGenError::unsupported(
            Some(&self.id),
            AssetGenOperation::EditImage,
        ))
    }

    fn image_to_3d(&self, req: &ImageTo3dRequest) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        Err(AssetGenError::unsupported(
            Some(&self.id),
            AssetGenOperation::ImageTo3d,
        ))
    }

    fn remove_bg(&self, req: &RemoveBgRequest) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        Err(AssetGenError::unsupported(
            Some(&self.id),
            AssetGenOperation::RemoveBg,
        ))
    }

    fn job_status(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        Err(AssetGenError::job_not_found(Some(&self.id), job_id))
    }

    fn cancel_job(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        Err(AssetGenError::job_not_found(Some(&self.id), job_id))
    }
}

fn assert_valid_png(bytes: &[u8]) {
    assert!(bytes.len() > 33, "png bytes too short: {}", bytes.len());
    assert_eq!(&bytes[0..8], PNG_MAGIC, "invalid PNG signature");
    assert_eq!(&bytes[12..16], b"IHDR", "missing IHDR chunk");
    let ihdr_len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    assert_eq!(ihdr_len, 13, "unexpected IHDR length");
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    assert!(width > 0 && height > 0, "PNG dimensions must be positive");
    let has_iend = bytes.windows(4).any(|w| w == b"IEND");
    assert!(has_iend, "missing IEND chunk");
}

fn assert_valid_glb(bytes: &[u8]) {
    assert!(bytes.len() >= 20, "glb bytes too short: {}", bytes.len());
    assert_eq!(&bytes[0..4], b"glTF", "invalid GLB magic");
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    assert_eq!(version, 2, "GLB version must be 2");
    let total_len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    assert_eq!(total_len, bytes.len(), "GLB header length mismatch");
    let chunk_len = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
    let chunk_type = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    assert_eq!(chunk_type, 0x4E4F_534A, "first GLB chunk must be JSON");
    assert!(20 + chunk_len <= bytes.len(), "GLB JSON chunk out of bounds");
    let json_text = std::str::from_utf8(&bytes[20..20 + chunk_len]).expect("GLB JSON UTF-8");
    parse_json(json_text.trim_end()).expect("GLB JSON chunk must parse");
}

fn assert_canonical_json_round_trip(val: &JsonValue) -> String {
    let canonical = to_json_canonical(val).expect("canonical JSON serialization");
    let parsed = parse_json(&canonical).expect("parse canonical JSON");
    assert_eq!(val, &parsed, "round-tripped JsonValue must match");
    let recanonical = to_json_canonical(&parsed).expect("re-serialize canonical JSON");
    assert_eq!(canonical, recanonical, "canonical serialization must be idempotent");
    canonical
}

fn assert_artifact_json_omits_bytes(obj: &BTreeMap<String, JsonValue>, expected_len: usize, expected_sha: &str) {
    assert!(!obj.contains_key("bytes"), "artifact JSON must not expose raw bytes");
    let byte_len = match obj.get("byte_len") {
        Some(JsonValue::Int(n)) => *n,
        other => panic!("expected byte_len integer, got {other:?}"),
    };
    assert_eq!(byte_len, i64::try_from(expected_len).expect("len fits i64"));
    let sha = match obj.get("sha256_hex") {
        Some(JsonValue::String(s)) => s.as_str(),
        other => panic!("expected sha256_hex string, got {other:?}"),
    };
    assert_eq!(sha, expected_sha);
}

#[test]
fn enum_strings_terminal_states_and_error_helpers() {
    assert_eq!(AssetGenOperation::GenerateImage.as_str(), "generate_image");
    assert_eq!(AssetGenOperation::EditImage.as_str(), "edit_image");
    assert_eq!(AssetGenOperation::ImageTo3d.as_str(), "image_to_3d");
    assert_eq!(AssetGenOperation::RemoveBg.as_str(), "remove_bg");
    assert_eq!(AssetGenOperation::ImageTo3d.to_string(), "image_to_3d");

    assert_eq!(AssetGenHealthState::Healthy.as_str(), "healthy");
    assert_eq!(AssetGenHealthState::Degraded.as_str(), "degraded");
    assert_eq!(AssetGenHealthState::Offline.as_str(), "offline");
    assert_eq!(AssetGenHealthState::Degraded.to_string(), "degraded");

    assert!(!AssetGenJobState::Queued.is_terminal());
    assert!(!AssetGenJobState::Running.is_terminal());
    assert!(AssetGenJobState::Succeeded.is_terminal());
    assert!(AssetGenJobState::Failed.is_terminal());
    assert!(AssetGenJobState::Cancelled.is_terminal());
    assert_eq!(AssetGenJobState::Cancelled.to_string(), "cancelled");

    assert_eq!(AssetGenArtifactKind::ImagePng.as_str(), "image_png");
    assert_eq!(AssetGenArtifactKind::ImageRgba.as_str(), "image_rgba");
    assert_eq!(AssetGenArtifactKind::MeshGlb.as_str(), "mesh_glb");
    assert_eq!(AssetGenArtifactKind::MeshObj.as_str(), "mesh_obj");
    assert_eq!(AssetGenArtifactKind::MaskPng.as_str(), "mask_png");
    assert_eq!(AssetGenArtifactKind::MetadataJson.as_str(), "metadata_json");

    let job_from_str = AssetGenJobId::from("job-1");
    let job_from_string = AssetGenJobId::from("job-1".to_string());
    assert_eq!(job_from_str, job_from_string);
    assert_eq!(job_from_str.as_ref(), "job-1");
    assert_eq!(job_from_str.to_string(), "job-1");

    let default_caps = AssetGenCapabilities::default();
    assert!(!default_caps.supports(AssetGenOperation::GenerateImage));
    assert!(!default_caps.supports(AssetGenOperation::EditImage));
    assert!(!default_caps.supports(AssetGenOperation::ImageTo3d));
    assert!(!default_caps.supports(AssetGenOperation::RemoveBg));

    let err_offline = AssetGenError::offline(Some("p"), "down");
    assert_eq!(err_offline.kind, AssetGenErrorKind::Offline);
    assert!(err_offline.retryable);
    assert!(err_offline.is_fallback_eligible());
    assert!(!err_offline.to_string().is_empty());

    let err_transport = AssetGenError::transport(Some("p"), "reset");
    assert!(err_transport.is_fallback_eligible());
    let err_timeout = AssetGenError::timeout(Some("p"), "deadline");
    assert!(err_timeout.is_fallback_eligible());

    let err_invalid = AssetGenError::invalid_request("bad");
    assert!(!err_invalid.is_fallback_eligible());
    assert!(!err_invalid.retryable);

    let err_backend = AssetGenError::backend_failure(Some("p"), "e500", "boom", false);
    assert!(!err_backend.is_fallback_eligible());

    let err_unsup = AssetGenError::unsupported(Some("p"), AssetGenOperation::RemoveBg);
    assert_eq!(err_unsup.kind, AssetGenErrorKind::UnsupportedOperation);
    assert!(!err_unsup.is_fallback_eligible());

    let err_missing = AssetGenError::provider_not_found("ghost");
    assert_eq!(err_missing.kind, AssetGenErrorKind::ProviderNotFound);
    assert!(!err_missing.is_fallback_eligible());

    let err_cancelled = AssetGenError::cancelled(Some("p"), &job_from_str);
    assert_eq!(err_cancelled.kind, AssetGenErrorKind::Cancelled);
    assert!(!err_cancelled.is_fallback_eligible());
}

#[test]
fn job_status_new_clamps_progress_bounds_and_nan() {
    let make = |p: f32| {
        AssetGenJobStatus::new(
            AssetGenJobId("j".to_string()),
            "mock",
            AssetGenOperation::GenerateImage,
            AssetGenJobState::Running,
            p,
            "msg",
            Vec::new(),
            None,
        )
        .progress
    };

    assert!((make(-0.5) - 0.0).abs() < f32::EPSILON);
    assert!((make(0.0) - 0.0).abs() < f32::EPSILON);
    assert!((make(0.42) - 0.42).abs() < f32::EPSILON);
    assert!((make(1.0) - 1.0).abs() < f32::EPSILON);
    assert!((make(1.75) - 1.0).abs() < f32::EPSILON);
    assert!((make(f32::NEG_INFINITY) - 0.0).abs() < f32::EPSILON);
    assert!((make(f32::INFINITY) - 1.0).abs() < f32::EPSILON);
    let nan_clamped = make(f32::NAN);
    assert!(!nan_clamped.is_nan());
    assert!((nan_clamped - 0.0).abs() < f32::EPSILON);
}

#[test]
fn generate_image_request_validation_cases() {
    let def = GenerateImageRequest::default();
    assert_eq!(def.format, "png");
    assert!(valid_generate_req("stone wall").validate().is_ok());

    for bad_prompt in ["", "   \t\n"] {
        let mut r = valid_generate_req("ok");
        r.prompt = bad_prompt.to_string();
        assert_eq!(r.validate().unwrap_err().kind, AssetGenErrorKind::InvalidRequest);
    }

    let mut r = valid_generate_req("ok");
    r.width = 0;
    assert_eq!(r.validate().unwrap_err().kind, AssetGenErrorKind::InvalidRequest);

    let mut r = valid_generate_req("ok");
    r.height = 0;
    assert_eq!(r.validate().unwrap_err().kind, AssetGenErrorKind::InvalidRequest);

    let mut r = valid_generate_req("ok");
    r.steps = Some(0);
    assert_eq!(r.validate().unwrap_err().kind, AssetGenErrorKind::InvalidRequest);
    r.steps = Some(1);
    assert!(r.validate().is_ok());

    for bad_gs in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.01] {
        let mut r = valid_generate_req("ok");
        r.guidance_scale = Some(bad_gs);
        assert_eq!(r.validate().unwrap_err().kind, AssetGenErrorKind::InvalidRequest);
    }
    let mut r = valid_generate_req("ok");
    r.guidance_scale = Some(0.0);
    assert!(r.validate().is_ok());

    r.format = "  ".to_string();
    assert_eq!(r.validate().unwrap_err().kind, AssetGenErrorKind::InvalidRequest);
}

#[test]
fn edit_image_request_validation_cases() {
    let def = EditImageRequest::default();
    assert_eq!(def.format, "png");
    assert!((def.strength - 0.75).abs() < f32::EPSILON);
    assert!(valid_edit_req("add moss").validate().is_ok());

    let mut r = valid_edit_req("add moss");
    r.mask_image = None;
    assert!(r.validate().is_ok());

    let mut r = valid_edit_req("add moss");
    r.source_image.clear();
    assert_eq!(r.validate().unwrap_err().kind, AssetGenErrorKind::InvalidRequest);

    let mut r = valid_edit_req("add moss");
    r.mask_image = Some(Vec::new());
    assert_eq!(r.validate().unwrap_err().kind, AssetGenErrorKind::InvalidRequest);

    let mut r = valid_edit_req("   ");
    assert_eq!(r.validate().unwrap_err().kind, AssetGenErrorKind::InvalidRequest);
    r.prompt = "ok".to_string();

    for bad_strength in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.01, 1.01] {
        let mut rs = r.clone();
        rs.strength = bad_strength;
        assert_eq!(rs.validate().unwrap_err().kind, AssetGenErrorKind::InvalidRequest);
    }
    for ok_strength in [0.0, 0.5, 1.0] {
        let mut rs = r.clone();
        rs.strength = ok_strength;
        assert!(rs.validate().is_ok());
    }

    r.steps = Some(0);
    assert_eq!(r.validate().unwrap_err().kind, AssetGenErrorKind::InvalidRequest);
    r.steps = Some(2);
    r.format = String::new();
    assert_eq!(r.validate().unwrap_err().kind, AssetGenErrorKind::InvalidRequest);
}

#[test]
fn image_to_3d_and_remove_bg_request_validation_cases() {
    let def3d = ImageTo3dRequest::default();
    assert_eq!(def3d.mesh_format, "glb");
    assert!(def3d.generate_textures);
    assert!(valid_image_to_3d_req().validate().is_ok());

    let mut r3d = valid_image_to_3d_req();
    r3d.source_image.clear();
    assert_eq!(r3d.validate().unwrap_err().kind, AssetGenErrorKind::InvalidRequest);

    let mut r3d = valid_image_to_3d_req();
    r3d.target_polycount = Some(0);
    assert_eq!(r3d.validate().unwrap_err().kind, AssetGenErrorKind::InvalidRequest);

    let mut r3d = valid_image_to_3d_req();
    r3d.mesh_format = "   ".to_string();
    assert_eq!(r3d.validate().unwrap_err().kind, AssetGenErrorKind::InvalidRequest);

    let def_rm = RemoveBgRequest::default();
    assert_eq!(def_rm.format, "png");
    assert!(valid_remove_bg_req().validate().is_ok());

    let mut rrm = valid_remove_bg_req();
    rrm.source_image.clear();
    assert_eq!(rrm.validate().unwrap_err().kind, AssetGenErrorKind::InvalidRequest);

    let mut rrm = valid_remove_bg_req();
    rrm.format = String::new();
    assert_eq!(rrm.validate().unwrap_err().kind, AssetGenErrorKind::InvalidRequest);
}

#[test]
fn offline_fallback_provider_validates_then_returns_actionable_offline_error() {
    let provider = OfflineFallbackProvider::new();
    let info = provider.info();
    assert_eq!(info.id, OFFLINE_PROVIDER_ID);
    assert!(!info.capabilities.generate_image);
    assert!(!info.capabilities.edit_image);
    assert!(!info.capabilities.image_to_3d);
    assert!(!info.capabilities.remove_bg);

    let health = provider.health_check();
    assert_eq!(health.provider_id, OFFLINE_PROVIDER_ID);
    assert_eq!(health.state, AssetGenHealthState::Offline);
    assert_eq!(health.active_jobs, 0);
    assert!(!health.message.trim().is_empty());

    assert_eq!(
        provider.generate_image(&GenerateImageRequest::default()).unwrap_err().kind,
        AssetGenErrorKind::InvalidRequest
    );
    assert_eq!(
        provider.edit_image(&EditImageRequest::default()).unwrap_err().kind,
        AssetGenErrorKind::InvalidRequest
    );
    assert_eq!(
        provider.image_to_3d(&ImageTo3dRequest::default()).unwrap_err().kind,
        AssetGenErrorKind::InvalidRequest
    );
    assert_eq!(
        provider.remove_bg(&RemoveBgRequest::default()).unwrap_err().kind,
        AssetGenErrorKind::InvalidRequest
    );

    let errs = [
        provider.generate_image(&valid_generate_req("brick")).unwrap_err(),
        provider.edit_image(&valid_edit_req("cracks")).unwrap_err(),
        provider.image_to_3d(&valid_image_to_3d_req()).unwrap_err(),
        provider.remove_bg(&valid_remove_bg_req()).unwrap_err(),
    ];
    for err in errs {
        assert_eq!(err.kind, AssetGenErrorKind::Offline);
        assert_eq!(err.provider_id.as_deref(), Some(OFFLINE_PROVIDER_ID));
        assert!(err.retryable);
        assert!(err.message.len() >= 16, "offline message should be actionable: {}", err.message);
    }

    let missing_id = AssetGenJobId("missing".to_string());
    let st_err = provider.job_status(&missing_id).unwrap_err();
    assert_eq!(st_err.kind, AssetGenErrorKind::JobNotFound);
    assert_eq!(st_err.provider_id.as_deref(), Some(OFFLINE_PROVIDER_ID));

    let cancel_err = provider.cancel_job(&missing_id).unwrap_err();
    assert_eq!(cancel_err.kind, AssetGenErrorKind::JobNotFound);
    assert_eq!(cancel_err.provider_id.as_deref(), Some(OFFLINE_PROVIDER_ID));
}

#[test]
fn mock_provider_sync_all_four_operations_produce_valid_headers() {
    let provider = DeterministicMockProvider::default();
    assert_eq!(provider.health_check().state, AssetGenHealthState::Healthy);
    let caps = provider.capabilities();
    assert!(caps.supports(AssetGenOperation::GenerateImage));
    assert!(caps.supports(AssetGenOperation::EditImage));
    assert!(caps.supports(AssetGenOperation::ImageTo3d));
    assert!(caps.supports(AssetGenOperation::RemoveBg));
    assert!(!caps.async_jobs);
    assert!(caps.cancellation);

    let png_resp = provider.generate_image(&valid_generate_req("cobblestone")).unwrap();
    assert_eq!(png_resp.state, AssetGenJobState::Succeeded);
    assert_eq!(png_resp.artifacts.len(), 1);
    let png_art = &png_resp.artifacts[0];
    assert_eq!(png_art.kind, AssetGenArtifactKind::ImagePng);
    assert_valid_png(&png_art.bytes);
    assert_eq!(png_art.sha256_hex, sha256_hex(&png_art.bytes));

    let mut rgba_req = valid_generate_req("cobblestone");
    rgba_req.format = "rgba".to_string();
    let rgba_resp = provider.generate_image(&rgba_req).unwrap();
    let rgba_art = &rgba_resp.artifacts[0];
    assert_eq!(rgba_art.kind, AssetGenArtifactKind::ImageRgba);
    let w = rgba_art.width.expect("rgba width");
    let h = rgba_art.height.expect("rgba height");
    assert_eq!(rgba_art.bytes.len(), (w * h * 4) as usize);
    assert_eq!(rgba_art.sha256_hex, sha256_hex(&rgba_art.bytes));

    let edit_resp = provider.edit_image(&valid_edit_req("add ivy")).unwrap();
    assert_eq!(edit_resp.artifacts[0].kind, AssetGenArtifactKind::ImagePng);
    assert_valid_png(&edit_resp.artifacts[0].bytes);
    assert_eq!(edit_resp.artifacts[0].sha256_hex, sha256_hex(&edit_resp.artifacts[0].bytes));

    let rm_resp = provider.remove_bg(&valid_remove_bg_req()).unwrap();
    let rm_art = &rm_resp.artifacts[0];
    assert_eq!(rm_art.kind, AssetGenArtifactKind::ImagePng);
    assert_valid_png(&rm_art.bytes);
    assert_eq!(rm_art.bytes[25], 6, "remove_bg PNG should use RGBA color type 6");
    assert_eq!(rm_art.sha256_hex, sha256_hex(&rm_art.bytes));

    let glb_resp = provider.image_to_3d(&valid_image_to_3d_req()).unwrap();
    let glb_art = &glb_resp.artifacts[0];
    assert_eq!(glb_art.kind, AssetGenArtifactKind::MeshGlb);
    assert_valid_glb(&glb_art.bytes);
    assert_eq!(glb_art.sha256_hex, sha256_hex(&glb_art.bytes));

    let mut obj_req = valid_image_to_3d_req();
    obj_req.mesh_format = "obj".to_string();
    let obj_resp = provider.image_to_3d(&obj_req).unwrap();
    let obj_art = &obj_resp.artifacts[0];
    assert_eq!(obj_art.kind, AssetGenArtifactKind::MeshObj);
    let obj_text = std::str::from_utf8(&obj_art.bytes).expect("OBJ must be valid UTF-8");
    assert!(obj_text.lines().any(|l| l.starts_with("v ")), "OBJ missing vertices: {obj_text}");
    assert!(obj_text.lines().any(|l| l.starts_with("f ")), "OBJ missing faces: {obj_text}");
    assert_eq!(obj_art.sha256_hex, sha256_hex(&obj_art.bytes));
}

#[test]
fn mock_provider_determinism_across_instances_seeds_and_prompts() {
    let a = mock_with_id("det");
    let b = mock_with_id("det");

    let req1 = valid_generate_req("rusty panel");
    let r1 = a.generate_image(&req1).unwrap();
    let r2 = b.generate_image(&req1).unwrap();
    assert_eq!(r1.artifacts[0].bytes, r2.artifacts[0].bytes);
    assert_eq!(r1.artifacts[0].sha256_hex, r2.artifacts[0].sha256_hex);

    let mut req_diff_seed = valid_generate_req("rusty panel");
    req_diff_seed.seed = Some(99);
    let r_seed = a.generate_image(&req_diff_seed).unwrap();
    assert_ne!(r1.artifacts[0].sha256_hex, r_seed.artifacts[0].sha256_hex);

    let req_diff_prompt = valid_generate_req("polished steel panel");
    let r_prompt = a.generate_image(&req_diff_prompt).unwrap();
    assert_ne!(r1.artifacts[0].sha256_hex, r_prompt.artifacts[0].sha256_hex);

    let mut req_default_seed = valid_generate_req("rusty panel");
    req_default_seed.seed = None;
    let r_def = a.generate_image(&req_default_seed).unwrap();
    assert_eq!(r_def.seed_used, Some(42));
    assert_ne!(r1.artifacts[0].sha256_hex, r_def.artifacts[0].sha256_hex);
}

#[test]
fn mock_provider_injectable_per_operation_failures_and_offline_toggle() {
    let injected = AssetGenError::transport(Some("fail-mock"), "simulated socket drop");
    let provider = DeterministicMockProvider::new(MockProviderConfig {
        provider_id: "fail-mock".to_string(),
        fail_operations: BTreeMap::from([(AssetGenOperation::GenerateImage, injected.clone())]),
        ..Default::default()
    });

    assert_eq!(provider.generate_image(&valid_generate_req("x")).unwrap_err(), injected);
    assert!(provider.edit_image(&valid_edit_req("x")).is_ok());
    assert!(provider.image_to_3d(&valid_image_to_3d_req()).is_ok());
    assert!(provider.remove_bg(&valid_remove_bg_req()).is_ok());

    provider.set_operation_failure(AssetGenOperation::GenerateImage, None);
    assert!(provider.generate_image(&valid_generate_req("x")).is_ok());

    provider.set_offline(true);
    assert_eq!(provider.health_check().state, AssetGenHealthState::Offline);
    assert_eq!(
        provider.generate_image(&GenerateImageRequest::default()).unwrap_err().kind,
        AssetGenErrorKind::InvalidRequest
    );
    assert_eq!(
        provider.generate_image(&valid_generate_req("x")).unwrap_err().kind,
        AssetGenErrorKind::Offline
    );
    assert_eq!(
        provider.edit_image(&valid_edit_req("x")).unwrap_err().kind,
        AssetGenErrorKind::Offline
    );
    assert_eq!(
        provider.image_to_3d(&valid_image_to_3d_req()).unwrap_err().kind,
        AssetGenErrorKind::Offline
    );
    assert_eq!(
        provider.remove_bg(&valid_remove_bg_req()).unwrap_err().kind,
        AssetGenErrorKind::Offline
    );

    provider.set_offline(false);
    assert_eq!(provider.health_check().state, AssetGenHealthState::Healthy);
    assert!(provider.generate_image(&valid_generate_req("x")).is_ok());
}

#[test]
fn mock_provider_async_staged_lifecycle_cancellation_and_unknown_job() {
    let sync_ref = mock_with_id("async-mock");
    let expected_sha = sync_ref
        .generate_image(&valid_generate_req("forest canopy"))
        .unwrap()
        .artifacts[0]
        .sha256_hex
        .clone();

    let provider = DeterministicMockProvider::new(MockProviderConfig {
        provider_id: "async-mock".to_string(),
        async_staged: true,
        async_steps: 3,
        ..Default::default()
    });
    assert!(provider.capabilities().async_jobs);

    let resp = provider.generate_image(&valid_generate_req("forest canopy")).unwrap();
    assert_eq!(resp.state, AssetGenJobState::Queued);
    assert!(resp.artifacts.is_empty());
    assert_eq!(provider.active_job_count(), 1);

    let s1 = provider.advance_job(&resp.job_id).unwrap();
    assert_eq!(s1.state, AssetGenJobState::Running);
    assert!(s1.progress > 0.0 && s1.progress < 1.0);
    assert!(s1.artifacts.is_empty());

    let s2 = provider.job_status(&resp.job_id).unwrap();
    assert_eq!(s2.state, AssetGenJobState::Running);
    assert!(s2.progress > s1.progress && s2.progress < 1.0);
    assert!(s2.artifacts.is_empty());

    let s3 = provider.advance_job(&resp.job_id).unwrap();
    assert_eq!(s3.state, AssetGenJobState::Succeeded);
    assert!((s3.progress - 1.0).abs() < f32::EPSILON);
    assert_eq!(s3.artifacts.len(), 1);
    assert_eq!(s3.artifacts[0].sha256_hex, expected_sha);
    assert_eq!(provider.active_job_count(), 0);

    // Cancelling a succeeded job must leave it Succeeded.
    let cancel_done = provider.cancel_job(&resp.job_id).unwrap();
    assert_eq!(cancel_done.state, AssetGenJobState::Succeeded);
    assert_eq!(cancel_done.artifacts.len(), 1);

    // Cancel a Queued job and confirm it stays Cancelled.
    let q_resp = provider.generate_image(&valid_generate_req("queued job")).unwrap();
    let q_cancelled = provider.cancel_job(&q_resp.job_id).unwrap();
    assert_eq!(q_cancelled.state, AssetGenJobState::Cancelled);
    assert_eq!(provider.job_status(&q_resp.job_id).unwrap().state, AssetGenJobState::Cancelled);
    assert_eq!(provider.advance_job(&q_resp.job_id).unwrap().state, AssetGenJobState::Cancelled);

    // Cancel a Running job and confirm it stays Cancelled.
    let r_resp = provider.generate_image(&valid_generate_req("running job")).unwrap();
    assert_eq!(provider.advance_job(&r_resp.job_id).unwrap().state, AssetGenJobState::Running);
    let r_cancelled = provider.cancel_job(&r_resp.job_id).unwrap();
    assert_eq!(r_cancelled.state, AssetGenJobState::Cancelled);
    assert_eq!(provider.job_status(&r_resp.job_id).unwrap().state, AssetGenJobState::Cancelled);
    assert_eq!(provider.advance_job(&r_resp.job_id).unwrap().state, AssetGenJobState::Cancelled);

    // Unknown job IDs return JobNotFound.
    let unknown = AssetGenJobId("does-not-exist".to_string());
    assert_eq!(provider.job_status(&unknown).unwrap_err().kind, AssetGenErrorKind::JobNotFound);
    assert_eq!(provider.advance_job(&unknown).unwrap_err().kind, AssetGenErrorKind::JobNotFound);
    assert_eq!(provider.cancel_job(&unknown).unwrap_err().kind, AssetGenErrorKind::JobNotFound);

    // async_steps: 0 is treated as 1 step.
    let one_step = DeterministicMockProvider::new(MockProviderConfig {
        provider_id: "one-step".to_string(),
        async_staged: true,
        async_steps: 0,
        ..Default::default()
    });
    let r0 = one_step.generate_image(&valid_generate_req("fast")).unwrap();
    assert_eq!(r0.state, AssetGenJobState::Queued);
    assert_eq!(one_step.job_status(&r0.job_id).unwrap().state, AssetGenJobState::Succeeded);
}

#[test]
fn mock_provider_thread_safety_across_spawned_threads() {
    let provider = Arc::new(DeterministicMockProvider::new(MockProviderConfig {
        provider_id: "mt-mock".to_string(),
        async_staged: true,
        async_steps: 2,
        ..Default::default()
    }));

    let mut handles = Vec::new();
    for i in 0..4u64 {
        let p = Arc::clone(&provider);
        handles.push(thread::spawn(move || {
            let mut req = valid_generate_req(&format!("thread-prompt-{i}"));
            req.seed = Some(100 + i);
            let h = p.health_check();
            assert_eq!(h.state, AssetGenHealthState::Healthy);

            let resp = p.generate_image(&req).unwrap();
            assert_eq!(resp.state, AssetGenJobState::Queued);
            let _ = p.job_status(&resp.job_id).unwrap();
            let done = p.job_status(&resp.job_id).unwrap();
            assert_eq!(done.state, AssetGenJobState::Succeeded);
            assert_valid_png(&done.artifacts[0].bytes);
            assert_eq!(done.artifacts[0].sha256_hex, sha256_hex(&done.artifacts[0].bytes));
            resp.job_id
        }));
    }

    let mut ids = Vec::new();
    for h in handles {
        ids.push(h.join().expect("worker thread completed"));
    }
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 4, "concurrent submissions must yield unique job IDs");
    assert_eq!(provider.active_job_count(), 0);
}

#[test]
fn registry_constructors_listing_health_and_active_management() {
    let empty = AssetGenRegistry::new();
    assert_eq!(empty.active_provider_id(), None);
    assert!(empty.list_providers().is_empty());
    assert_eq!(empty.fallback_policy(), FallbackPolicy::FallbackToOffline);
    assert_eq!(empty.health_check(None).state, AssetGenHealthState::Offline);

    let mut reg = AssetGenRegistry::default();
    assert_eq!(reg.active_provider_id(), Some(OFFLINE_PROVIDER_ID));
    assert_eq!(reg.list_providers().len(), 1);
    assert_eq!(reg.list_providers()[0].id, OFFLINE_PROVIDER_ID);

    let mut reg_explicit = AssetGenRegistry::with_offline_default();
    assert_eq!(reg_explicit.active_provider_id(), Some(OFFLINE_PROVIDER_ID));
    assert_eq!(reg_explicit.set_active(OFFLINE_PROVIDER_ID), Ok(()));

    assert!(reg.register(Box::new(mock_with_id("zeta"))).is_none());
    assert!(reg.register(Box::new(mock_with_id("alpha"))).is_none());
    assert!(reg.register(Box::new(mock_with_id("mid"))).is_none());
    assert!(reg.register(Box::new(mock_with_id("mid"))).is_some());

    let ids: Vec<String> = reg.list_providers().into_iter().map(|p| p.id).collect();
    assert_eq!(ids, vec!["alpha", "mid", "offline", "zeta"]);

    let health_ids: Vec<String> = reg.probe_all_health().into_iter().map(|h| h.provider_id).collect();
    assert_eq!(health_ids, vec!["alpha", "mid", "offline", "zeta"]);

    assert_eq!(
        reg.set_active("unknown").unwrap_err().kind,
        AssetGenErrorKind::ProviderNotFound
    );
    reg.set_active("alpha").unwrap();
    assert_eq!(reg.active_provider_id(), Some("alpha"));
    assert_eq!(reg.health_check(None).provider_id, "alpha");
    assert_eq!(reg.health_check(None).state, AssetGenHealthState::Healthy);
    assert_eq!(reg.health_check(Some("zeta")).state, AssetGenHealthState::Healthy);
    assert_eq!(reg.health_check(Some("missing")).state, AssetGenHealthState::Offline);

    assert!(reg.unregister("alpha").is_some());
    assert_eq!(reg.active_provider_id(), None);
}

#[test]
fn registry_strict_and_fallback_to_offline_policies() {
    let mut reg = AssetGenRegistry::new();
    reg.set_fallback_policy(FallbackPolicy::Strict);
    assert_eq!(
        reg.generate_image(&valid_generate_req("a")).unwrap_err().kind,
        AssetGenErrorKind::Offline
    );

    reg.set_fallback_policy(FallbackPolicy::FallbackToOffline);
    let fb = reg.generate_image(&valid_generate_req("a")).unwrap_err();
    assert_eq!(fb.kind, AssetGenErrorKind::Offline);
    assert_eq!(fb.provider_id.as_deref(), Some(OFFLINE_PROVIDER_ID));

    let offline_mock = DeterministicMockProvider::new(MockProviderConfig {
        provider_id: "off".to_string(),
        offline: true,
        ..Default::default()
    });
    let transport_mock = DeterministicMockProvider::new(MockProviderConfig {
        provider_id: "trans".to_string(),
        fail_operations: BTreeMap::from([(
            AssetGenOperation::GenerateImage,
            AssetGenError::transport(Some("trans"), "conn reset"),
        )]),
        ..Default::default()
    });
    let timeout_mock = DeterministicMockProvider::new(MockProviderConfig {
        provider_id: "time".to_string(),
        fail_operations: BTreeMap::from([(
            AssetGenOperation::GenerateImage,
            AssetGenError::timeout(Some("time"), "timed out"),
        )]),
        ..Default::default()
    });

    reg.register(Box::new(offline_mock));
    reg.register(Box::new(transport_mock));
    reg.register(Box::new(timeout_mock));
    reg.register(Box::new(IncapableProvider::new("incap")));

    // Strict surfaces each error directly.
    reg.set_fallback_policy(FallbackPolicy::Strict);
    reg.set_active("off").unwrap();
    let e = reg.generate_image(&valid_generate_req("a")).unwrap_err();
    assert_eq!(e.kind, AssetGenErrorKind::Offline);
    assert_eq!(e.provider_id.as_deref(), Some("off"));

    reg.set_active("trans").unwrap();
    let e = reg.generate_image(&valid_generate_req("a")).unwrap_err();
    assert_eq!(e.kind, AssetGenErrorKind::Transport);

    reg.set_active("time").unwrap();
    let e = reg.generate_image(&valid_generate_req("a")).unwrap_err();
    assert_eq!(e.kind, AssetGenErrorKind::Timeout);

    reg.set_active("incap").unwrap();
    let e = reg.generate_image(&valid_generate_req("a")).unwrap_err();
    assert_eq!(e.kind, AssetGenErrorKind::UnsupportedOperation);

    // FallbackToOffline routes offline/transport/timeout errors to OFFLINE_PROVIDER_ID.
    reg.set_fallback_policy(FallbackPolicy::FallbackToOffline);
    for id in ["off", "trans", "time"] {
        reg.set_active(id).unwrap();
        let e = reg.generate_image(&valid_generate_req("a")).unwrap_err();
        assert_eq!(e.kind, AssetGenErrorKind::Offline);
        assert_eq!(e.provider_id.as_deref(), Some(OFFLINE_PROVIDER_ID));
    }
}

#[test]
fn registry_fallback_to_first_healthy_skips_bad_candidates_in_order() {
    let mut reg = AssetGenRegistry::new();
    reg.set_fallback_policy(FallbackPolicy::FallbackToFirstHealthy);

    reg.register(Box::new(DeterministicMockProvider::new(MockProviderConfig {
        provider_id: "0_offline".to_string(),
        offline: true,
        ..Default::default()
    })));
    reg.register(Box::new(IncapableProvider::new("1_incapable")));
    reg.register(Box::new(DeterministicMockProvider::new(MockProviderConfig {
        provider_id: "2_transport".to_string(),
        fail_operations: BTreeMap::from([(
            AssetGenOperation::GenerateImage,
            AssetGenError::transport(Some("2_transport"), "down"),
        )]),
        ..Default::default()
    })));
    reg.register(Box::new(mock_with_id("3_healthy")));
    reg.register(Box::new(mock_with_id("4_healthy")));

    reg.set_active("0_offline").unwrap();
    let resp = reg.generate_image(&valid_generate_req("granite")).unwrap();
    assert_eq!(resp.provider_id, "3_healthy");
    assert_eq!(reg.job_provider(&resp.job_id), Some("3_healthy"));

    // Incapable active also falls back to first healthy capable provider.
    reg.set_active("1_incapable").unwrap();
    let resp2 = reg.generate_image(&valid_generate_req("slate")).unwrap();
    assert_eq!(resp2.provider_id, "3_healthy");

    // When no healthy capable provider exists, fall back to offline.
    let mut none_reg = AssetGenRegistry::new();
    none_reg.set_fallback_policy(FallbackPolicy::FallbackToFirstHealthy);
    none_reg.register(Box::new(IncapableProvider::new("only_incap")));
    none_reg.set_active("only_incap").unwrap();
    let err = none_reg.generate_image(&valid_generate_req("slate")).unwrap_err();
    assert_eq!(err.kind, AssetGenErrorKind::Offline);
    assert_eq!(err.provider_id.as_deref(), Some(OFFLINE_PROVIDER_ID));
}

#[test]
fn registry_does_not_mask_non_fallback_errors() {
    for policy in [
        FallbackPolicy::FallbackToOffline,
        FallbackPolicy::FallbackToFirstHealthy,
    ] {
        let mut reg = AssetGenRegistry::new();
        reg.set_fallback_policy(policy);
        reg.register(Box::new(DeterministicMockProvider::new(MockProviderConfig {
            provider_id: "a_primary".to_string(),
            fail_operations: BTreeMap::from([(
                AssetGenOperation::GenerateImage,
                AssetGenError::backend_failure(Some("a_primary"), "gpu_oom", "out of memory", false),
            )]),
            ..Default::default()
        })));
        reg.register(Box::new(mock_with_id("z_backup")));
        reg.set_active("a_primary").unwrap();

        assert_eq!(
            reg.generate_image(&GenerateImageRequest::default()).unwrap_err().kind,
            AssetGenErrorKind::InvalidRequest
        );
        let backend_err = reg.generate_image(&valid_generate_req("metal")).unwrap_err();
        assert_eq!(backend_err.kind, AssetGenErrorKind::BackendFailure);
        assert_eq!(backend_err.provider_id.as_deref(), Some("a_primary"));
        assert_eq!(backend_err.code, "gpu_oom");
    }
}

#[test]
fn registry_tracks_job_routes_across_active_provider_switches() {
    let mut reg = AssetGenRegistry::new();
    let alpha = DeterministicMockProvider::new(MockProviderConfig {
        provider_id: "alpha".to_string(),
        async_staged: true,
        async_steps: 3,
        ..Default::default()
    });
    let beta = mock_with_id("beta");

    reg.register(Box::new(alpha));
    reg.register(Box::new(beta));
    reg.set_active("alpha").unwrap();

    let submitted = reg.generate_image(&valid_generate_req("marble")).unwrap();
    assert_eq!(submitted.provider_id, "alpha");
    assert_eq!(submitted.state, AssetGenJobState::Queued);
    assert_eq!(reg.job_provider(&submitted.job_id), Some("alpha"));

    // Switch active provider to beta; status and cancel must still route to alpha.
    reg.set_active("beta").unwrap();
    let polled = reg.job_status(&submitted.job_id).unwrap();
    assert_eq!(polled.provider_id, "alpha");
    assert_eq!(polled.state, AssetGenJobState::Running);

    let cancelled = reg.cancel_job(&submitted.job_id).unwrap();
    assert_eq!(cancelled.provider_id, "alpha");
    assert_eq!(cancelled.state, AssetGenJobState::Cancelled);

    let unknown = AssetGenJobId("unknown-job".to_string());
    assert_eq!(reg.job_status(&unknown).unwrap_err().kind, AssetGenErrorKind::JobNotFound);
}

#[test]
fn json_serialization_canonical_round_trip_and_no_raw_bytes() {
    let raw = vec![10u8, 20, 30, 40, 50];
    let mut metadata = BTreeMap::new();
    metadata.insert("source".to_string(), "unit-test".to_string());
    let artifact = AssetGenArtifact::new(
        "art-1",
        AssetGenArtifactKind::ImagePng,
        "image/png",
        "sample.png",
        raw.clone(),
        Some(4),
        Some(4),
        metadata,
    );
    let art_json = artifact.to_json();
    let art_obj = match &art_json {
        JsonValue::Object(m) => m,
        other => panic!("expected artifact JSON object, got {other:?}"),
    };
    assert_artifact_json_omits_bytes(art_obj, raw.len(), &artifact.sha256_hex);
    assert_canonical_json_round_trip(&art_json);

    let caps = AssetGenCapabilities {
        generate_image: true,
        edit_image: true,
        image_to_3d: false,
        remove_bg: true,
        async_jobs: true,
        cancellation: true,
        max_resolution: [1024, 1024],
        supported_image_formats: vec!["png".to_string(), "rgba".to_string()],
        supported_mesh_formats: vec!["glb".to_string()],
    };
    assert_canonical_json_round_trip(&caps.to_json());

    let info = AssetGenProviderInfo {
        id: "mock".to_string(),
        display_name: "Mock Provider".to_string(),
        kind: "mock".to_string(),
        endpoint: Some("mock://mock".to_string()),
        capabilities: caps,
    };
    assert_canonical_json_round_trip(&info.to_json());

    let health = AssetGenHealth {
        provider_id: "mock".to_string(),
        state: AssetGenHealthState::Healthy,
        latency_ms: Some(12),
        message: "ok".to_string(),
        active_jobs: 2,
    };
    assert_canonical_json_round_trip(&health.to_json());

    let err = AssetGenError::backend_failure(Some("mock"), "err_code", "something failed", true);
    assert_canonical_json_round_trip(&err.to_json());

    let status = AssetGenJobStatus::new(
        AssetGenJobId("job-42".to_string()),
        "mock",
        AssetGenOperation::GenerateImage,
        AssetGenJobState::Succeeded,
        1.0,
        "done",
        vec![artifact.clone()],
        Some(err),
    );
    let status_json = status.to_json();
    assert_canonical_json_round_trip(&status_json);
    if let JsonValue::Object(m) = &status_json
        && let Some(JsonValue::Array(arts)) = m.get("artifacts")
        && let JsonValue::Object(first) = &arts[0]
    {
        assert_artifact_json_omits_bytes(first, raw.len(), &artifact.sha256_hex);
    } else {
        panic!("expected artifacts array inside job status JSON");
    }

    let response = AssetGenResponse {
        job_id: AssetGenJobId("job-42".to_string()),
        provider_id: "mock".to_string(),
        operation: AssetGenOperation::GenerateImage,
        state: AssetGenJobState::Succeeded,
        artifacts: vec![artifact.clone()],
        seed_used: Some(7),
        warnings: vec!["preview resolution".to_string()],
    };
    let resp_json = response.to_json();
    assert_canonical_json_round_trip(&resp_json);
    if let JsonValue::Object(m) = &resp_json
        && let Some(JsonValue::Array(arts)) = m.get("artifacts")
        && let JsonValue::Object(first) = &arts[0]
    {
        assert_artifact_json_omits_bytes(first, raw.len(), &artifact.sha256_hex);
    } else {
        panic!("expected artifacts array inside response JSON");
    }
}
