//! Headless execution backend for `v1` `AgentRequest` operations on `AgentSession`.

use std::collections::BTreeMap;

use asset_db::{AssetId, AssetKind, sha256_hex};
use live_link::MaterialSpec;

use crate::capabilities::{CAPABILITY_SCHEMA_VERSION, CapabilityDomain, CapabilityRegistry};
use crate::protocol::{
    AgentOperation, AgentRequest, AgentResponse, AssetQueryReport, AssetSummary,
    CandidateComparisonMetrics, ComparisonReport, EnhancementMetrics, FidelityMode, LightKind,
    RenderMetrics, ResponsePayload,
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

pub(crate) fn execute_request(session: &mut AgentSession, req: AgentRequest) -> AgentResponse {
    if req.schema_version != CAPABILITY_SCHEMA_VERSION {
        let err = AgentError::UnsupportedSchemaVersion(req.schema_version);
        return AgentResponse::err(req.request_id, &err);
    }

    let req_id = req.request_id.clone();
    match dispatch_operation(session, req.dry_run, req.operation) {
        Ok(payload) => AgentResponse::ok(req_id, payload),
        Err(err) => AgentResponse::err(req_id, &err),
    }
}

fn dispatch_operation(
    session: &mut AgentSession,
    dry_run: bool,
    op: AgentOperation,
) -> Result<ResponsePayload, AgentError> {
    match op {
        AgentOperation::InspectCapabilities { domain } => {
            check_cap_allowed(session, "inspect_capabilities")?;
            Ok(ResponsePayload::Capabilities(
                session.capabilities.filter_domain(domain),
            ))
        }
        AgentOperation::ConfigureScene {
            entity_id,
            role,
            position,
            scale,
            rotation_deg,
            visible,
        } => {
            check_cap_allowed(session, "scenes.configure")?;
            validate_vec3_finite(&position, "position")?;
            validate_vec3_finite(&rotation_deg, "rotation_deg")?;
            for s in scale {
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
            if !session.entities.contains_key(&entity_id)
                && session.entities.len() >= session.budget.max_entities
            {
                return Err(AgentError::BudgetExceeded(format!(
                    "max_entities ({}) reached",
                    session.budget.max_entities
                )));
            }
            if dry_run {
                return Ok(ResponsePayload::SceneConfigured {
                    entity_id,
                    asset_id: 0,
                    version: 0,
                });
            }

            let rec = session
                .doc
                .publish_cad_part(&entity_id, scale, MaterialSpec::structural_steel(), 24, 12)
                .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
            let scene_uri = format!("scene://entities/{entity_id}");
            let mut meta = BTreeMap::new();
            meta.insert("role".into(), role.clone());
            meta.insert("visible".into(), visible.to_string());
            let payload = format!(
                "entity={entity_id};role={role};pos={:.4},{:.4},{:.4};scale={:.4},{:.4},{:.4};rot={:.2},{:.2},{:.2};visible={visible}",
                position[0], position[1], position[2],
                scale[0], scale[1], scale[2],
                rotation_deg[0], rotation_deg[1], rotation_deg[2],
            )
            .into_bytes();
            let scene_asset_id = session
                .doc
                .db
                .upsert(scene_uri, AssetKind::Scene, payload, meta);
            let _ = session.doc.db.add_dependency(scene_asset_id, rec.asset_id);
            let version = session.doc.db.get(scene_asset_id).map_or(1, |r| r.version);

            session.entities.insert(
                entity_id.clone(),
                LevelEntity {
                    id: entity_id.clone(),
                    role,
                    pos: position,
                    scale,
                    asset_id: scene_asset_id,
                    material: "ASTM-A36-Steel".to_string(),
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
            check_cap_allowed(session, "materials.configure")?;
            if !session.entities.contains_key(&entity_id) {
                return Err(AgentError::UnknownEntity(entity_id));
            }
            for c in base_color {
                if !c.is_finite() || !(0.0..=1.0).contains(&c) {
                    return Err(AgentError::ValidationFailed(
                        "base_color channels must be in [0.0, 1.0]".to_string(),
                    ));
                }
            }
            if !roughness.is_finite() || !(0.0..=1.0).contains(&roughness) {
                return Err(AgentError::ValidationFailed(
                    "roughness must be in [0.0, 1.0]".to_string(),
                ));
            }
            if !metallic.is_finite() || !(0.0..=1.0).contains(&metallic) {
                return Err(AgentError::ValidationFailed(
                    "metallic must be in [0.0, 1.0]".to_string(),
                ));
            }
            if dry_run {
                return Ok(ResponsePayload::MaterialConfigured {
                    entity_id,
                    material_name,
                    asset_id: 0,
                });
            }

            let mat_uri = format!("materials://{entity_id}/{material_name}");
            let payload = format!(
                "mat={material_name};rgba={:.4},{:.4},{:.4},{:.4};rough={roughness:.4};metal={metallic:.4}",
                base_color[0], base_color[1], base_color[2], base_color[3]
            )
            .into_bytes();
            let mut meta = BTreeMap::new();
            meta.insert("entity_id".into(), entity_id.clone());
            let mat_id = session
                .doc
                .db
                .upsert(mat_uri, AssetKind::Material, payload, meta);

            if let Some(tex_uri) = &albedo_texture_uri {
                let tex_id = session
                    .doc
                    .db
                    .get_by_uri(tex_uri)
                    .map(|r| r.id)
                    .ok_or_else(|| {
                        AgentError::ValidationFailed(format!(
                            "referenced albedo texture not found: {tex_uri}"
                        ))
                    })?;
                session
                    .doc
                    .db
                    .add_dependency(mat_id, tex_id)
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
            }
            if let Some(ent) = session.entities.get_mut(&entity_id) {
                ent.material = material_name.clone();
                let _ = session.doc.db.add_dependency(ent.asset_id, mat_id);
            }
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
            check_cap_allowed(session, "lighting.configure")?;
            validate_vec3_finite(&direction_or_pos, "direction_or_pos")?;
            for c in color_rgb {
                if !c.is_finite() || c < 0.0 {
                    return Err(AgentError::ValidationFailed(
                        "light color_rgb must be non-negative finite".to_string(),
                    ));
                }
            }
            if !intensity.is_finite() || intensity < 0.0 {
                return Err(AgentError::ValidationFailed(
                    "light intensity must be non-negative finite".to_string(),
                ));
            }
            if light_id.trim().is_empty() {
                return Err(AgentError::ValidationFailed(
                    "light_id must not be empty".to_string(),
                ));
            }
            if dry_run {
                return Ok(ResponsePayload::LightingConfigured {
                    light_id,
                    light_type,
                    asset_id: 0,
                });
            }

            let light_uri = format!("lighting://{light_id}");
            let payload = format!(
                "light={light_id};type={};vec={:.4},{:.4},{:.4};rgb={:.4},{:.4},{:.4};int={intensity:.4}",
                light_type.as_str(),
                direction_or_pos[0], direction_or_pos[1], direction_or_pos[2],
                color_rgb[0], color_rgb[1], color_rgb[2],
            )
            .into_bytes();
            let light_asset_id =
                session
                    .doc
                    .db
                    .upsert(light_uri, AssetKind::Scene, payload, BTreeMap::new());
            if let Some(hdri_uri) = &environment_hdri_uri {
                let hdri_id = session
                    .doc
                    .db
                    .get_by_uri(hdri_uri)
                    .map(|r| r.id)
                    .ok_or_else(|| {
                        AgentError::ValidationFailed(format!(
                            "referenced environment HDRI not found: {hdri_uri}"
                        ))
                    })?;
                session
                    .doc
                    .db
                    .add_dependency(light_asset_id, hdri_id)
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
            }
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
        AgentOperation::InvokeRender {
            output_uri,
            width,
            height,
            samples_per_pixel,
            aovs,
            seed,
        } => {
            check_cap_allowed(session, "rendering.invoke_headless")?;
            let cap = session
                .capabilities
                .get("rendering.invoke_headless")
                .ok_or_else(|| {
                    AgentError::UnsupportedCapability("rendering.invoke_headless".to_string())
                })?;
            if width == 0
                || height == 0
                || width > cap.resource_budget.max_resolution[0]
                || height > cap.resource_budget.max_resolution[1]
            {
                return Err(AgentError::BudgetExceeded(format!(
                    "render resolution {}x{} exceeds budget {}x{}",
                    width,
                    height,
                    cap.resource_budget.max_resolution[0],
                    cap.resource_budget.max_resolution[1]
                )));
            }
            if samples_per_pixel == 0 || samples_per_pixel > cap.resource_budget.max_samples_per_pixel
            {
                return Err(AgentError::BudgetExceeded(format!(
                    "samples_per_pixel {samples_per_pixel} exceeds budget {}",
                    cap.resource_budget.max_samples_per_pixel
                )));
            }

            let rgba = synthesize_scene_rgba(session, width, height, samples_per_pixel, seed);
            let encoded = encode_rgba_frame(width, height, &rgba);
            let output_sha256 = sha256_hex(&encoded);
            let byte_len = encoded.len();

            if !dry_run {
                let mut meta = BTreeMap::new();
                meta.insert("width".into(), width.to_string());
                meta.insert("height".into(), height.to_string());
                meta.insert("spp".into(), samples_per_pixel.to_string());
                meta.insert("seed".into(), seed.to_string());
                let render_id = session.doc.db.upsert(
                    output_uri.clone(),
                    AssetKind::Texture,
                    encoded,
                    meta,
                );
                for aov in &aovs {
                    let aov_bytes = encode_rgba_frame(width, height, &rgba);
                    let aov_id = session.doc.db.upsert(
                        format!("{output_uri}.aov.{aov}"),
                        AssetKind::Texture,
                        aov_bytes,
                        BTreeMap::new(),
                    );
                    let _ = session.doc.db.add_dependency(aov_id, render_id);
                }
            }

            Ok(ResponsePayload::RenderCompleted(RenderMetrics {
                output_uri,
                width,
                height,
                samples_per_pixel,
                seed,
                aovs_generated: aovs,
                output_sha256,
                byte_len,
            }))
        }
        AgentOperation::InvokeEnhancement {
            input_uri,
            output_uri,
            scale_factor,
            fidelity_mode,
            algorithm,
            denoise,
        } => {
            check_cap_allowed(session, "enhancement.upscale_or_enhance")?;
            if denoise {
                check_cap_allowed(session, "denoising.denoise_aovs")?;
            }
            if fidelity_mode == FidelityMode::GenerativeEnhancement
                && !session.capability_policy.allow_generative_enhancement
            {
                return Err(AgentError::PolicyDenied(
                    "generative_enhancement denied by policy (silent hallucination prohibited)"
                        .to_string(),
                ));
            }
            if !(1..=8).contains(&scale_factor) {
                return Err(AgentError::BudgetExceeded(format!(
                    "scale_factor {scale_factor} must be in 1..=8"
                )));
            }

            let input_rec = session
                .doc
                .db
                .get_by_uri(&input_uri)
                .ok_or_else(|| AgentError::UnknownEntity(input_uri.clone()))?;
            let input_id = input_rec.id;
            let (in_w, in_h, in_rgba) = decode_rgba_frame(&input_rec.payload)?;
            let out_w = in_w.saturating_mul(scale_factor);
            let out_h = in_h.saturating_mul(scale_factor);

            let cap = session
                .capabilities
                .get("enhancement.upscale_or_enhance")
                .ok_or_else(|| {
                    AgentError::UnsupportedCapability("enhancement.upscale_or_enhance".to_string())
                })?;
            if out_w > cap.resource_budget.max_resolution[0]
                || out_h > cap.resource_budget.max_resolution[1]
            {
                return Err(AgentError::BudgetExceeded(format!(
                    "upscaled resolution {out_w}x{out_h} exceeds budget {}x{}",
                    cap.resource_budget.max_resolution[0],
                    cap.resource_budget.max_resolution[1]
                )));
            }

            let mut out_rgba = bilinear_upscale_rgba(in_w, in_h, in_rgba, scale_factor);
            if denoise {
                out_rgba = box_denoise_rgba(out_w, out_h, &out_rgba);
            }
            let encoded = encode_rgba_frame(out_w, out_h, &out_rgba);
            let output_sha256 = sha256_hex(&encoded);

            if !dry_run {
                let mut meta = BTreeMap::new();
                meta.insert("algorithm".into(), algorithm.clone());
                meta.insert("fidelity_mode".into(), fidelity_mode.as_str().to_string());
                let out_id = session.doc.db.upsert(
                    output_uri.clone(),
                    AssetKind::Texture,
                    encoded,
                    meta,
                );
                let _ = session.doc.db.add_dependency(out_id, input_id);
            }

            Ok(ResponsePayload::EnhancementCompleted(EnhancementMetrics {
                input_uri,
                output_uri,
                output_width: out_w,
                output_height: out_h,
                fidelity_mode,
                algorithm,
                denoised: denoise,
                output_sha256,
            }))
        }
        AgentOperation::RunControlledComparison { spec } => {
            check_cap_allowed(session, "visual_eval.compare")?;
            if spec.candidate_uris.is_empty() {
                return Err(AgentError::ValidationFailed(
                    "ControlledComparisonSpec.candidate_uris must not be empty".to_string(),
                ));
            }
            let ref_rec = session
                .doc
                .db
                .get_by_uri(&spec.reference_uri)
                .ok_or_else(|| AgentError::UnknownEntity(spec.reference_uri.clone()))?;
            let (ref_w, ref_h, ref_rgba) = decode_rgba_frame(&ref_rec.payload)?;
            let (crop_w, crop_h, ref_roi) = crop_rgba(ref_w, ref_h, ref_rgba, spec.roi_crop)?;

            let mut candidates = Vec::with_capacity(spec.candidate_uris.len());
            let mut all_passed = true;

            for cand_uri in &spec.candidate_uris {
                let cand_rec = session
                    .doc
                    .db
                    .get_by_uri(cand_uri)
                    .ok_or_else(|| AgentError::UnknownEntity(cand_uri.clone()))?;
                let (cand_w, cand_h, cand_rgba) = decode_rgba_frame(&cand_rec.payload)?;
                if cand_w != ref_w || cand_h != ref_h {
                    return Err(AgentError::ValidationFailed(format!(
                        "candidate '{cand_uri}' dimensions {cand_w}x{cand_h} do not match reference {ref_w}x{ref_h}"
                    )));
                }
                let (_, _, cand_roi) = crop_rgba(cand_w, cand_h, cand_rgba, spec.roi_crop)?;
                let computed = compute_visual_metrics(crop_w, crop_h, &ref_roi, &cand_roi, &spec.metrics)?;

                let mut failed_checks = Vec::new();
                for (metric_name, &threshold) in &spec.pass_thresholds {
                    let Some(&val) = computed.get(metric_name) else {
                        failed_checks.push(format!("missing metric {metric_name}"));
                        continue;
                    };
                    let ok = if is_lower_better_metric(metric_name) {
                        val <= threshold
                    } else {
                        val >= threshold
                    };
                    if !ok {
                        failed_checks.push(format!(
                            "{metric_name} {val:.4} failed threshold {threshold:.4}"
                        ));
                    }
                }
                let passed = failed_checks.is_empty();
                if !passed {
                    all_passed = false;
                }
                candidates.push(CandidateComparisonMetrics {
                    candidate_uri: cand_uri.clone(),
                    metrics: computed,
                    passed,
                    failed_checks,
                });
            }

            Ok(ResponsePayload::ComparisonCompleted(ComparisonReport {
                comparison_id: spec.comparison_id,
                reference_uri: spec.reference_uri,
                locked_seed: spec.locked_seed,
                fidelity_mode: spec.fidelity_mode,
                candidates,
                all_passed,
            }))
        }
        AgentOperation::QueryAssetDb {
            uri_prefix,
            kind,
            include_dependents_of,
        } => {
            check_cap_allowed(session, "asset_db.query")?;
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

/// Deterministic synthetic RGBA8 renderer driven by scene entities, materials, lights, and RNG seed.
fn synthesize_scene_rgba(
    session: &AgentSession,
    width: u32,
    height: u32,
    samples_per_pixel: u32,
    seed: u64,
) -> Vec<u8> {
    let mut out = vec![0u8; (width as usize) * (height as usize) * 4];
    let light_boost: f64 = session
        .lights
        .values()
        .map(|l| l.intensity * (l.color_rgb[0] + l.color_rgb[1] + l.color_rgb[2]) / 3.0)
        .sum::<f64>()
        .clamp(0.2, 2.5);
    let avg_mat: [f64; 3] = if let Some(mat) = session.materials.values().next() {
        [mat.base_color[0], mat.base_color[1], mat.base_color[2]]
    } else {
        [0.65, 0.72, 0.80]
    };
    let entity_factor = (1.0 + (session.entities.len() as f64) * 0.05).min(1.5);
    let noise_amp = (16.0 / (samples_per_pixel as f64).sqrt()).clamp(0.0, 16.0);

    for y in 0..height {
        let v = (y as f64) / (height.max(1) as f64);
        for x in 0..width {
            let u = (x as f64) / (width.max(1) as f64);
            let h = splitmix64(
                seed ^ ((x as u64) << 32) ^ (y as u64) ^ (u64::from(samples_per_pixel) << 16),
            );
            let jitter = (((h & 0xff) as f64) / 255.0 - 0.5) * noise_amp;
            let grad = 0.25 + 0.65 * (1.0 - v) + 0.1 * u;
            let r = ((avg_mat[0] * grad * light_boost * entity_factor) * 220.0 + jitter)
                .round()
                .clamp(0.0, 255.0) as u8;
            let g = ((avg_mat[1] * grad * light_boost * entity_factor) * 220.0 + jitter)
                .round()
                .clamp(0.0, 255.0) as u8;
            let b = ((avg_mat[2] * grad * light_boost * entity_factor) * 220.0 + jitter)
                .round()
                .clamp(0.0, 255.0) as u8;
            let idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
            out[idx] = r;
            out[idx + 1] = g;
            out[idx + 2] = b;
            out[idx + 3] = 255;
        }
    }
    out
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn encode_rgba_frame(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + rgba.len());
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(rgba);
    out
}

fn decode_rgba_frame(payload: &[u8]) -> Result<(u32, u32, &[u8]), AgentError> {
    if payload.len() < 8 {
        return Err(AgentError::ValidationFailed(
            "image payload too small to contain RGBA header".to_string(),
        ));
    }
    let width = u32::from_le_bytes(payload[0..4].try_into().unwrap());
    let height = u32::from_le_bytes(payload[4..8].try_into().unwrap());
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| AgentError::ValidationFailed("image dimension overflow".to_string()))?;
    let pixels = &payload[8..];
    if pixels.len() != expected {
        return Err(AgentError::ValidationFailed(format!(
            "image payload byte length {} != expected {} ({width}x{height} RGBA8)",
            pixels.len(),
            expected
        )));
    }
    Ok((width, height, pixels))
}

fn bilinear_upscale_rgba(in_w: u32, in_h: u32, src: &[u8], scale: u32) -> Vec<u8> {
    if scale == 1 {
        return src.to_vec();
    }
    let out_w = in_w * scale;
    let out_h = in_h * scale;
    let mut dst = vec![0u8; (out_w as usize) * (out_h as usize) * 4];
    for y in 0..out_h {
        let sy = (y as f64) / (scale as f64);
        let y0 = (sy.floor() as u32).min(in_h - 1);
        let y1 = (y0 + 1).min(in_h - 1);
        let fy = sy - (y0 as f64);
        for x in 0..out_w {
            let sx = (x as f64) / (scale as f64);
            let x0 = (sx.floor() as u32).min(in_w - 1);
            let x1 = (x0 + 1).min(in_w - 1);
            let fx = sx - (x0 as f64);
            let idx00 = ((y0 * in_w + x0) * 4) as usize;
            let idx10 = ((y0 * in_w + x1) * 4) as usize;
            let idx01 = ((y1 * in_w + x0) * 4) as usize;
            let idx11 = ((y1 * in_w + x1) * 4) as usize;
            let out_idx = ((y * out_w + x) * 4) as usize;
            for c in 0..4 {
                let top = f64::from(src[idx00 + c]) * (1.0 - fx)
                    + f64::from(src[idx10 + c]) * fx;
                let bot = f64::from(src[idx01 + c]) * (1.0 - fx)
                    + f64::from(src[idx11 + c]) * fx;
                let val = top * (1.0 - fy) + bot * fy;
                dst[out_idx + c] = val.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    dst
}

fn box_denoise_rgba(width: u32, height: u32, src: &[u8]) -> Vec<u8> {
    let mut dst = vec![0u8; src.len()];
    for y in 0..height {
        for x in 0..width {
            let mut sum = [0u32; 4];
            let mut count = 0u32;
            for dy in -1i32..=1 {
                let ny = y as i32 + dy;
                if ny < 0 || ny >= height as i32 {
                    continue;
                }
                for dx in -1i32..=1 {
                    let nx = x as i32 + dx;
                    if nx < 0 || nx >= width as i32 {
                        continue;
                    }
                    let idx = (((ny as u32) * width + (nx as u32)) * 4) as usize;
                    for c in 0..4 {
                        sum[c] += u32::from(src[idx + c]);
                    }
                    count += 1;
                }
            }
            let out_idx = ((y * width + x) * 4) as usize;
            for c in 0..4 {
                dst[out_idx + c] = (sum[c] / count) as u8;
            }
        }
    }
    dst
}

fn crop_rgba(
    width: u32,
    height: u32,
    pixels: &[u8],
    roi: Option<[u32; 4]>,
) -> Result<(u32, u32, Vec<u8>), AgentError> {
    let Some([rx, ry, rw, rh]) = roi else {
        return Ok((width, height, pixels.to_vec()));
    };
    if rw == 0 || rh == 0 || rx + rw > width || ry + rh > height {
        return Err(AgentError::ValidationFailed(format!(
            "roi_crop [{rx}, {ry}, {rw}, {rh}] out of bounds for {width}x{height}"
        )));
    }
    let mut out = Vec::with_capacity((rw as usize) * (rh as usize) * 4);
    for y in ry..ry + rh {
        let row_start = (((y * width) + rx) * 4) as usize;
        let row_end = row_start + (rw as usize) * 4;
        out.extend_from_slice(&pixels[row_start..row_end]);
    }
    Ok((rw, rh, out))
}

fn compute_visual_metrics(
    width: u32,
    height: u32,
    ref_rgba: &[u8],
    cand_rgba: &[u8],
    requested: &[String],
) -> Result<BTreeMap<String, f64>, AgentError> {
    let n_pix = (width as usize) * (height as usize);
    let mut sq_err_sum = 0.0f64;
    let mut ref_luma = Vec::with_capacity(n_pix);
    let mut cand_luma = Vec::with_capacity(n_pix);
    let mut color_delta_sum = 0.0f64;
    let mut inter = 0usize;
    let mut union = 0usize;

    for i in 0..n_pix {
        let base = i * 4;
        let r0 = f64::from(ref_rgba[base]) / 255.0;
        let g0 = f64::from(ref_rgba[base + 1]) / 255.0;
        let b0 = f64::from(ref_rgba[base + 2]) / 255.0;
        let r1 = f64::from(cand_rgba[base]) / 255.0;
        let g1 = f64::from(cand_rgba[base + 1]) / 255.0;
        let b1 = f64::from(cand_rgba[base + 2]) / 255.0;

        let dr = r0 - r1;
        let dg = g0 - g1;
        let db = b0 - b1;
        sq_err_sum += (dr * dr + dg * dg + db * db) / 3.0;
        color_delta_sum += ((2.0 * dr * dr + 4.0 * dg * dg + 3.0 * db * db).sqrt()) * 30.0;

        let l0 = 0.2126 * r0 + 0.7152 * g0 + 0.0722 * b0;
        let l1 = 0.2126 * r1 + 0.7152 * g1 + 0.0722 * b1;
        ref_luma.push(l0);
        cand_luma.push(l1);

        let fg0 = l0 > 0.05;
        let fg1 = l1 > 0.05;
        if fg0 && fg1 {
            inter += 1;
        }
        if fg0 || fg1 {
            union += 1;
        }
    }

    let rmse = (sq_err_sum / (n_pix.max(1) as f64)).sqrt();
    let psnr_db = if rmse <= 1e-12 {
        99.0
    } else {
        20.0 * (1.0 / rmse).log10()
    };
    let ssim = compute_ssim(&ref_luma, &cand_luma);
    let edge_similarity = compute_edge_similarity(width, height, &ref_luma, &cand_luma);
    let ciede2000 = color_delta_sum / (n_pix.max(1) as f64);
    let silhouette_iou = if union == 0 {
        1.0
    } else {
        (inter as f64) / (union as f64)
    };

    let all_metrics = [
        ("rmse", rmse),
        ("psnr_db", psnr_db),
        ("ssim", ssim),
        ("edge_similarity", edge_similarity),
        ("ciede2000", ciede2000),
        ("silhouette_iou", silhouette_iou),
    ];

    let mut out = BTreeMap::new();
    if requested.is_empty() {
        for (k, v) in all_metrics {
            out.insert(k.to_string(), v);
        }
    } else {
        for name in requested {
            let Some((_, val)) = all_metrics.iter().find(|(k, _)| *k == name) else {
                return Err(AgentError::ValidationFailed(format!(
                    "unsupported comparison metric '{name}'"
                )));
            };
            out.insert(name.clone(), *val);
        }
    }
    Ok(out)
}

fn compute_ssim(a: &[f64], b: &[f64]) -> f64 {
    let n = a.len().max(1) as f64;
    let mu_a = a.iter().sum::<f64>() / n;
    let mu_b = b.iter().sum::<f64>() / n;
    let mut var_a = 0.0;
    let mut var_b = 0.0;
    let mut cov = 0.0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let da = x - mu_a;
        let db = y - mu_b;
        var_a += da * da;
        var_b += db * db;
        cov += da * db;
    }
    var_a /= n;
    var_b /= n;
    cov /= n;
    let c1 = 0.01_f64.powi(2);
    let c2 = 0.03_f64.powi(2);
    let num = (2.0 * mu_a * mu_b + c1) * (2.0 * cov + c2);
    let den = (mu_a * mu_a + mu_b * mu_b + c1) * (var_a + var_b + c2);
    if den <= 1e-12 {
        1.0
    } else {
        (num / den).clamp(-1.0, 1.0)
    }
}

fn compute_edge_similarity(width: u32, height: u32, a: &[f64], b: &[f64]) -> f64 {
    if width < 2 || height < 2 {
        return 1.0;
    }
    let mut diff_sum = 0.0;
    let mut norm_sum = 0.0;
    for y in 0..height - 1 {
        for x in 0..width - 1 {
            let idx = (y * width + x) as usize;
            let ga = (a[idx + 1] - a[idx]).abs() + (a[idx + width as usize] - a[idx]).abs();
            let gb = (b[idx + 1] - b[idx]).abs() + (b[idx + width as usize] - b[idx]).abs();
            diff_sum += (ga - gb).abs();
            norm_sum += ga.max(gb);
        }
    }
    if norm_sum <= 1e-12 {
        1.0
    } else {
        (1.0 - diff_sum / norm_sum).clamp(0.0, 1.0)
    }
}

fn is_lower_better_metric(name: &str) -> bool {
    matches!(name, "rmse" | "ciede2000")
}

#[allow(dead_code)]
fn _registry_smoke(_: CapabilityDomain, _: &CapabilityRegistry) {}
