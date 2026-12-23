//! Layer-0 pure protocol/policy/state dispatcher for `v1` `AgentRequest` operations.
//!
//! Per ADR 0005, `core/agent-api` sits at Layer 0 and holds pure schema, policy, budget, and
//! `LiveDocument` / `AssetDb` metadata operations only — zero fake raster, upscale, or
//! visual-eval shadow mocks. Compute-backed operations (`InvokeRender`, `InvokeEnhancement`,
//! `RunControlledComparison`) are validated here via [`preflight_request`] and executed by
//! Layer-3 host pipelines (`host/desktop-studio::CapabilityPipeline`) over real `path-tracer`
//! and `mediaio` engines.

use std::collections::BTreeMap;

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};

use crate::capabilities::CAPABILITY_SCHEMA_VERSION;
use crate::protocol::{
    AgentOperation, AgentRequest, AgentResponse, AssetQueryReport, AssetSummary, FidelityMode,
    LightKind, ResponsePayload,
};
use crate::{AgentError, AgentSession, LevelEntity};

#[derive(Debug, Clone, PartialEq)]
pub struct ConfiguredMaterial {
    pub entity_id: String,
    pub material_name: String,
    pub base_color: [f64; 4],
    pub roughness: f64,
    pub metallic: f64,
    pub albedo_texture_uri: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConfiguredLight {
    pub light_id: String,
    pub light_type: LightKind,
    pub direction_or_pos: [f64; 3],
    pub color_rgb: [f64; 3],
    pub intensity: f64,
    pub environment_hdri_uri: Option<String>,
}

/// Policy flags governing AI capability boundaries beyond base command/entity limits.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CapabilityPolicy {
    pub allow_generative_enhancement: bool,
    pub denied_capabilities: Vec<String>,
}

/// Renderers write texture records. Refuse an output that would replace a
/// scene input, including an AOV alias or a provider's default destination.
pub fn check_render_target(session: &AgentSession, uri: &str) -> Result<(), AgentError> {
    if uri.trim().is_empty() || uri.contains('\0') {
        return Err(AgentError::ValidationFailed(
            "output_uri must be nonblank and contain no NUL".to_string(),
        ));
    }
    if session
        .doc
        .db
        .get_by_uri(uri)
        .is_some_and(|r| r.kind != AssetKind::Texture)
        || session
            .materials
            .values()
            .any(|m| m.albedo_texture_uri.as_deref() == Some(uri))
        || session
            .lights
            .values()
            .any(|l| l.environment_hdri_uri.as_deref() == Some(uri))
    {
        return Err(AgentError::ValidationFailed(format!(
            "render output would overwrite a scene input or non-texture asset: {uri}"
        )));
    }
    Ok(())
}

fn require_texture(db: &AssetDb, uri: &str, role: &str) -> Result<AssetId, AgentError> {
    let record = db.get_by_uri(uri).ok_or_else(|| {
        AgentError::ValidationFailed(format!("referenced {role} not found: {uri}"))
    })?;
    if record.kind != AssetKind::Texture {
        return Err(AgentError::ValidationFailed(format!(
            "referenced {role} must be a texture: {uri}"
        )));
    }
    Ok(record.id)
}

/// Stage a record and just its managed texture edge on the caller's candidate
/// database. Replacing a binding must not keep the old texture as a dependency.
fn stage_binding(
    db: &mut AssetDb,
    uri: String,
    kind: AssetKind,
    payload: Vec<u8>,
    mut metadata: BTreeMap<String, String>,
    key: &str,
    texture: Option<&str>,
) -> Result<AssetId, AgentError> {
    let previous = db.get_by_uri(&uri);
    if previous.is_some_and(|record| record.kind != kind) {
        return Err(AgentError::ValidationFailed(format!(
            "configuration target has a different asset kind: {uri}"
        )));
    }
    let old_texture = previous
        .and_then(|record| record.metadata.get(key))
        .and_then(|path| db.get_by_uri(path))
        .map(|record| record.id);
    if let Some(path) = texture {
        metadata.insert(key.into(), path.to_string());
    }
    let id = db.upsert(uri, kind, payload, metadata);
    if let Some(old) = old_texture {
        db.remove_dependency(id, old);
    }
    if let Some(path) = texture {
        let target = require_texture(db, path, key)?;
        db.add_dependency(id, target)
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
    }
    Ok(id)
}

/// Validates schema version, capability policy, resource budgets, and parameter bounds
/// for any `v1` [`AgentRequest`] without mutating session state or running compute backends.
pub fn preflight_request(session: &AgentSession, req: &AgentRequest) -> Result<(), AgentError> {
    AgentRequest::validate_id(&req.request_id)?;
    if req.schema_version != CAPABILITY_SCHEMA_VERSION {
        return Err(AgentError::UnsupportedSchemaVersion(
            req.schema_version.clone(),
        ));
    }
    match &req.operation {
        AgentOperation::InspectCapabilities { .. } => {
            check_cap_allowed(session, "inspect_capabilities")
        }
        AgentOperation::ConfigureScene {
            entity_id,
            position,
            scale,
            rotation_deg,
            ..
        } => {
            check_cap_allowed(session, "scenes.configure")?;
            validate_vec3_finite(position, "position")?;
            validate_vec3_finite(rotation_deg, "rotation_deg")?;
            for &s in scale {
                if !s.is_finite() || s <= 0.0 {
                    return Err(AgentError::ValidationFailed(
                        "scene scale components must be positive finite".to_string(),
                    ));
                }
            }
            if entity_id.trim().is_empty() {
                return Err(AgentError::ValidationFailed(
                    "entity_id must not be empty".to_string(),
                ));
            }
            if session
                .doc
                .db
                .get_by_uri(&format!("scene://entities/{entity_id}"))
                .is_some_and(|asset| asset.kind != AssetKind::Scene)
            {
                return Err(AgentError::ValidationFailed(
                    "scene target has a different asset kind".into(),
                ));
            }
            if !session.entities.contains_key(entity_id)
                && session.entities.len() >= session.budget.max_entities
            {
                return Err(AgentError::BudgetExceeded(format!(
                    "max_entities ({}) reached",
                    session.budget.max_entities
                )));
            }
            Ok(())
        }
        AgentOperation::ConfigureMaterial {
            entity_id,
            base_color,
            roughness,
            metallic,
            albedo_texture_uri,
            ..
        } => {
            check_cap_allowed(session, "materials.configure")?;
            if !session.entities.contains_key(entity_id) {
                return Err(AgentError::UnknownEntity(entity_id.clone()));
            }
            for &c in base_color {
                if !c.is_finite() || !(0.0..=1.0).contains(&c) {
                    return Err(AgentError::ValidationFailed(
                        "base_color channels must be in [0.0, 1.0]".to_string(),
                    ));
                }
            }
            if !roughness.is_finite() || !(0.0..=1.0).contains(roughness) {
                return Err(AgentError::ValidationFailed(
                    "roughness must be in [0.0, 1.0]".to_string(),
                ));
            }
            if !metallic.is_finite() || !(0.0..=1.0).contains(metallic) {
                return Err(AgentError::ValidationFailed(
                    "metallic must be in [0.0, 1.0]".to_string(),
                ));
            }
            if let Some(uri) = albedo_texture_uri {
                require_texture(&session.doc.db, uri, "albedo texture")?;
            }
            Ok(())
        }
        AgentOperation::ConfigureLighting {
            light_id,
            light_type,
            direction_or_pos,
            color_rgb,
            intensity,
            environment_hdri_uri,
        } => {
            check_cap_allowed(session, "lighting.configure")?;
            validate_vec3_finite(direction_or_pos, "direction_or_pos")?;
            if *light_type == LightKind::Directional && *direction_or_pos == [0.0; 3] {
                return Err(AgentError::ValidationFailed(
                    "directional light requires a nonzero direction".into(),
                ));
            }
            for &c in color_rgb {
                if !c.is_finite() || c < 0.0 {
                    return Err(AgentError::ValidationFailed(
                        "light color_rgb must be non-negative finite".to_string(),
                    ));
                }
            }
            if !intensity.is_finite() || *intensity < 0.0 {
                return Err(AgentError::ValidationFailed(
                    "light intensity must be non-negative finite".to_string(),
                ));
            }
            if light_id.trim().is_empty() {
                return Err(AgentError::ValidationFailed(
                    "light_id must not be empty".to_string(),
                ));
            }
            if let Some(uri) = environment_hdri_uri {
                require_texture(&session.doc.db, uri, "environment HDRI")?;
            }
            Ok(())
        }
        AgentOperation::InvokeRender {
            output_uri,
            width,
            height,
            samples_per_pixel,
            aovs,
            ..
        } => {
            check_cap_allowed(session, "rendering.invoke_headless")?;
            check_render_target(session, output_uri)?;
            for (i, name) in aovs.iter().enumerate() {
                check_render_target(session, &format!("{output_uri}.aov.{name}"))?;
                if !matches!(name.as_str(), "albedo" | "normal" | "beauty" | "radiance")
                    || aovs[..i].contains(name)
                {
                    return Err(AgentError::ValidationFailed(format!(
                        "unsupported or duplicate aovs entry '{name}'"
                    )));
                }
            }
            let cap = session
                .capabilities
                .get("rendering.invoke_headless")
                .ok_or_else(|| {
                    AgentError::UnsupportedCapability("rendering.invoke_headless".to_string())
                })?;
            if *width == 0
                || *height == 0
                || *width > cap.resource_budget.max_resolution[0]
                || *height > cap.resource_budget.max_resolution[1]
            {
                return Err(AgentError::BudgetExceeded(format!(
                    "render resolution {}x{} exceeds budget {}x{}",
                    width,
                    height,
                    cap.resource_budget.max_resolution[0],
                    cap.resource_budget.max_resolution[1]
                )));
            }
            if *samples_per_pixel == 0
                || *samples_per_pixel > cap.resource_budget.max_samples_per_pixel
            {
                return Err(AgentError::BudgetExceeded(format!(
                    "samples_per_pixel {samples_per_pixel} exceeds budget {}",
                    cap.resource_budget.max_samples_per_pixel
                )));
            }
            Ok(())
        }
        AgentOperation::InvokeEnhancement {
            input_uri,
            output_uri,
            scale_factor,
            fidelity_mode,
            denoise,
            ..
        } => {
            check_cap_allowed(session, "enhancement.upscale_or_enhance")?;
            if *denoise {
                check_cap_allowed(session, "denoising.denoise_aovs")?;
            }
            if *fidelity_mode == FidelityMode::GenerativeEnhancement
                && !session.capability_policy.allow_generative_enhancement
            {
                return Err(AgentError::PolicyDenied(
                    "generative_enhancement denied by policy (silent hallucination prohibited)"
                        .to_string(),
                ));
            }
            if !(1..=8).contains(scale_factor) {
                return Err(AgentError::BudgetExceeded(format!(
                    "scale_factor {scale_factor} must be in 1..=8"
                )));
            }
            if [input_uri, output_uri].iter().any(|uri| uri.trim().is_empty() || uri.contains('\0')) {
                return Err(AgentError::ValidationFailed(
                    "input_uri and output_uri must be nonblank and contain no NUL".to_string(),
                ));
            }
            Ok(())
        }
        AgentOperation::RunControlledComparison { spec } => {
            check_cap_allowed(session, "visual_eval.compare")?;
            if spec.candidate_uris.is_empty() {
                return Err(AgentError::ValidationFailed(
                    "ControlledComparisonSpec.candidate_uris must not be empty".to_string(),
                ));
            }
            if let Some([_x, _y, w, h]) = spec.roi_crop
                && (w == 0 || h == 0)
            {
                return Err(AgentError::ValidationFailed(
                    "roi_crop width and height must be positive".to_string(),
                ));
            }
            for (metric_name, &threshold) in &spec.pass_thresholds {
                if !threshold.is_finite() {
                    return Err(AgentError::ValidationFailed(format!(
                        "pass_thresholds['{metric_name}'] must be finite"
                    )));
                }
            }
            Ok(())
        }
        AgentOperation::QueryAssetDb {
            kind,
            include_dependents_of,
            ..
        } => {
            check_cap_allowed(session, "asset_db.query")?;
            if let Some(k) = kind {
                k.parse::<AssetKind>()
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
            }
            if let Some(root_uri) = include_dependents_of
                && session.doc.db.get_by_uri(root_uri).is_none()
            {
                return Err(AgentError::UnknownEntity(root_uri.clone()));
            }
            Ok(())
        }
        AgentOperation::InvokeBackend {
            capability_id,
            backend_id,
            action,
            ..
        } => {
            check_cap_allowed(session, capability_id)?;
            if action.trim().is_empty() {
                return Err(AgentError::ValidationFailed(
                    "InvokeBackend action must not be empty".to_string(),
                ));
            }
            if let Some(bid) = backend_id {
                if session.capabilities.find_backend(capability_id, bid).is_none() {
                    return Err(AgentError::UnsupportedCapability(format!(
                        "backend '{bid}' is not registered for capability '{capability_id}'"
                    )));
                }
            } else if session.capabilities.default_backend(capability_id).is_none() {
                return Err(AgentError::UnsupportedCapability(format!(
                    "capability '{capability_id}' has no registered default backend"
                )));
            }
            Ok(())
        }
    }
}

pub(crate) fn execute_request(session: &mut AgentSession, req: AgentRequest) -> AgentResponse {
    let req_id = req.request_id.clone();
    if let Err(err) = preflight_request(session, &req) {
        return AgentResponse::err(req_id, &err);
    }

    match dispatch_layer0_operation(session, req.dry_run, req.operation) {
        Ok(payload) => AgentResponse::ok(req_id, payload),
        Err(err) => AgentResponse::err(req_id, &err),
    }
}

fn dispatch_layer0_operation(
    session: &mut AgentSession,
    dry_run: bool,
    op: AgentOperation,
) -> Result<ResponsePayload, AgentError> {
    match op {
        AgentOperation::InspectCapabilities { domain } => Ok(ResponsePayload::Capabilities(
            session.capabilities.filter_domain(domain),
        )),
        AgentOperation::ConfigureScene {
            entity_id,
            role,
            position,
            scale,
            rotation_deg,
            visible,
        } => {
            if dry_run {
                return Ok(ResponsePayload::SceneConfigured {
                    entity_id,
                    asset_id: 0,
                    version: 0,
                });
            }

            let scene_uri = format!("scene://entities/{entity_id}");
            let mut meta = BTreeMap::new();
            meta.insert("role".into(), role.clone());
            meta.insert("visible".into(), visible.to_string());
            // Keep the legacy human-readable payload and store a lossless XYZ
            // rotation alongside it. Sub-centidegree edits need their own revision.
            for (key, [x, y, z]) in [
                ("position", position),
                ("scale", scale),
                ("rotation_deg", rotation_deg),
            ] {
                meta.insert(key.into(), format!("{x},{y},{z}"));
            }
            meta.insert("unit".into(), "m".into());
            meta.insert("up_axis".into(), "Y".into());
            let payload = format!(
                "entity={entity_id};role={role};pos={:.4},{:.4},{:.4};scale={:.4},{:.4},{:.4};rot={:.2},{:.2},{:.2};visible={visible}",
                position[0],
                position[1],
                position[2],
                scale[0],
                scale[1],
                scale[2],
                rotation_deg[0],
                rotation_deg[1],
                rotation_deg[2],
            )
            .into_bytes();
            let scene_asset_id = session
                .doc
                .db
                .upsert(scene_uri, AssetKind::Scene, payload, meta);
            let version = session.doc.db.get(scene_asset_id).map_or(1, |r| r.version);
            let mat_name = session
                .entities
                .get(&entity_id)
                .map_or_else(|| "default".to_string(), |e| e.material.clone());

            session.entities.insert(
                entity_id.clone(),
                LevelEntity {
                    id: entity_id.clone(),
                    role,
                    pos: position,
                    scale,
                    asset_id: scene_asset_id,
                    material: mat_name,
                },
            );
            Ok(ResponsePayload::SceneConfigured {
                entity_id,
                asset_id: scene_asset_id.0,
                version,
            })
        }
        AgentOperation::ConfigureMaterial {
            entity_id,
            material_name,
            base_color,
            roughness,
            metallic,
            albedo_texture_uri,
        } => {
            let mat_uri = format!("materials://{entity_id}/{material_name}");
            let payload = format!(
                "mat={material_name};rgba={:.4},{:.4},{:.4},{:.4};rough={roughness:.4};metal={metallic:.4}",
                base_color[0], base_color[1], base_color[2], base_color[3]
            )
            .into_bytes();
            let mut meta = BTreeMap::new();
            meta.insert("entity_id".into(), entity_id.clone());
            let mut db = session.doc.db.clone();
            let mat_id = stage_binding(
                &mut db,
                mat_uri,
                AssetKind::Material,
                payload,
                meta,
                "albedo_texture_uri",
                albedo_texture_uri.as_deref(),
            )?;
            let entity = session
                .entities
                .get_mut(&entity_id)
                .ok_or_else(|| AgentError::UnknownEntity(entity_id.clone()))?;
            if let Some(previous) = session.materials.get(&entity_id)
                && let Some(old) = db
                    .get_by_uri(&format!("materials://{entity_id}/{}", previous.material_name))
                    .map(|r| r.id)
                && old != mat_id
            {
                db.remove_dependency(entity.asset_id, old);
            }
            db.add_dependency(entity.asset_id, mat_id)
                .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
            if dry_run {
                return Ok(ResponsePayload::MaterialConfigured {
                    entity_id,
                    material_name,
                    asset_id: 0,
                });
            }
            session.doc.db = db;
            entity.material = material_name.clone();
            session.materials.insert(
                entity_id.clone(),
                ConfiguredMaterial {
                    entity_id: entity_id.clone(),
                    material_name: material_name.clone(),
                    base_color,
                    roughness,
                    metallic,
                    albedo_texture_uri,
                },
            );
            Ok(ResponsePayload::MaterialConfigured {
                entity_id,
                material_name,
                asset_id: mat_id.0,
            })
        }
        AgentOperation::ConfigureLighting {
            light_id,
            light_type,
            direction_or_pos,
            color_rgb,
            intensity,
            environment_hdri_uri,
        } => {
            let light_uri = format!("lighting://{light_id}");
            let payload = format!(
                "light={light_id};type={};vec={:.4},{:.4},{:.4};rgb={:.4},{:.4},{:.4};int={intensity:.4}",
                light_type.as_str(),
                direction_or_pos[0],
                direction_or_pos[1],
                direction_or_pos[2],
                color_rgb[0],
                color_rgb[1],
                color_rgb[2],
            )
            .into_bytes();
            let mut db = session.doc.db.clone();
            let light_asset_id = stage_binding(
                &mut db,
                light_uri,
                AssetKind::Scene,
                payload,
                BTreeMap::new(),
                "environment_hdri_uri",
                environment_hdri_uri.as_deref(),
            )?;
            if dry_run {
                return Ok(ResponsePayload::LightingConfigured {
                    light_id,
                    light_type,
                    asset_id: 0,
                });
            }
            session.doc.db = db;
            session.lights.insert(
                light_id.clone(),
                ConfiguredLight {
                    light_id: light_id.clone(),
                    light_type,
                    direction_or_pos,
                    color_rgb,
                    intensity,
                    environment_hdri_uri,
                },
            );
            Ok(ResponsePayload::LightingConfigured {
                light_id,
                light_type,
                asset_id: light_asset_id.0,
            })
        }
        AgentOperation::InvokeRender { .. } => Err(AgentError::UnsupportedCapability(
            "rendering.invoke_headless requires Layer-3 CapabilityPipeline (path-tracer); Layer-0 mock removed".to_string(),
        )),
        AgentOperation::InvokeEnhancement { .. } => Err(AgentError::UnsupportedCapability(
            "enhancement.upscale_or_enhance requires Layer-3 CapabilityPipeline (mediaio); Layer-0 mock removed".to_string(),
        )),
        AgentOperation::RunControlledComparison { .. } => Err(AgentError::UnsupportedCapability(
            "visual_eval.compare requires Layer-3 CapabilityPipeline (mediaio::visual_eval); Layer-0 mock removed".to_string(),
        )),
        AgentOperation::InvokeBackend { capability_id, .. } => {
            Err(AgentError::UnsupportedCapability(format!(
                "{capability_id} requires Layer-3 CapabilityPipeline dispatch; Layer-0 mock prohibited"
            )))
        }
        AgentOperation::QueryAssetDb {
            uri_prefix,
            kind,
            include_dependents_of,
        } => {
            let kind_filter: Option<AssetKind> = match kind {
                Some(k) => Some(
                    k.parse()
                        .map_err(|e: asset_db::AssetDbError| AgentError::ValidationFailed(e.to_string()))?,
                ),
                None => None,
            };

            let dependent_filter: Option<Vec<AssetId>> = match include_dependents_of {
                Some(ref root_uri) => {
                    let root = session
                        .doc
                        .db
                        .get_by_uri(root_uri)
                        .ok_or_else(|| AgentError::UnknownEntity(root_uri.clone()))?;
                    Some(session.doc.db.transitive_dependents(root.id))
                }
                None => None,
            };

            let mut assets = Vec::new();
            for rec in session.doc.db.records() {
                if let Some(ref prefix) = uri_prefix
                    && !rec.uri.starts_with(prefix)
                {
                    continue;
                }
                if let Some(k) = kind_filter
                    && rec.kind != k
                {
                    continue;
                }
                if let Some(ref deps) = dependent_filter
                    && !deps.contains(&rec.id)
                {
                    continue;
                }
                let dependents = session
                    .doc
                    .db
                    .dependents(rec.id)
                    .into_iter()
                    .filter_map(|id| session.doc.db.get(id).map(|r| r.uri.clone()))
                    .collect();
                assets.push(AssetSummary {
                    id: rec.id.0,
                    uri: rec.uri.clone(),
                    kind: rec.kind.as_str().to_string(),
                    version: rec.version,
                    byte_len: rec.payload.len(),
                    sha256: sha256_hex(&rec.payload),
                    dependents,
                });
            }
            assets.sort_by(|a, b| a.uri.cmp(&b.uri));
            Ok(ResponsePayload::AssetQueryCompleted(AssetQueryReport {
                total_matched: assets.len(),
                assets,
            }))
        }
    }
}

fn check_cap_allowed(session: &AgentSession, cap_id: &str) -> Result<(), AgentError> {
    if session
        .capability_policy
        .denied_capabilities
        .iter()
        .any(|d| d == cap_id)
    {
        return Err(AgentError::PolicyDenied(format!(
            "capability '{cap_id}' denied by policy"
        )));
    }
    if cap_id != "inspect_capabilities" && session.capabilities.get(cap_id).is_none() {
        return Err(AgentError::UnsupportedCapability(cap_id.to_string()));
    }
    Ok(())
}

fn validate_vec3_finite(v: &[f64; 3], name: &str) -> Result<(), AgentError> {
    if v.iter().any(|x| !x.is_finite()) {
        return Err(AgentError::ValidationFailed(format!(
            "{name} must contain finite coordinates"
        )));
    }
    Ok(())
}
