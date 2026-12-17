//! `rendering.invoke_headless` providers (`embree4`, `studio_bvh`, `bvh_reference`) + scene/HDR helpers.

use std::collections::BTreeMap;

use agent_api::{
    AgentError, AgentSession, CapabilityContract, CapabilityOutcome, CapabilityProvider,
    ContractParameter, OutputFieldSpec, OutputShapeSpec, PolicyBudget, ProviderRegistry,
    ValidatedParams,
};
use asset_db::{AssetKind, sha256_hex};
use gpu::compute_rt::{
    GpuRtMaterial, GpuRtTriangle, INVALID_ID, MAT_DIFFUSE, RtCamera, RtEnvironment,
    RtRenderOptions, RtRenderParams, RtScene,
};
use mediaio::denoise::{
    AovBuffer, DenoiseInput, DenoiserBackendKind, DenoiserSelector, DenoiserWorkload,
    ImageDenoiser, JointATrousDenoiser, OidnConfig, OidnDenoiser, OidnDevicePreference,
};
use path_tracer::bvh::{Bvh, Triangle};
use path_tracer::cpu_rt::cpu_trace_with_accel;
use path_tracer::embree_rt::{CpuRtBackend, build_cpu_rt_accel};
use path_tracer::integrator::{RenderParams, render_candidate};
use path_tracer::material::PbrMaterial;
use path_tracer::math::Vec3 as PtVec3;
use path_tracer::scene::{Camera, DirectionalLight, Scene as PtScene};

use super::contract_from_registry;

pub const HDR_FRAME_MAGIC: &[u8; 8] = b"BSHDRF32";

pub fn register(reg: &mut ProviderRegistry) {
    reg.register(Box::new(CpuRtProvider::new("embree4")))
        .expect("register rendering.invoke_headless/embree4");
    reg.register(Box::new(CpuRtProvider::new("studio_bvh")))
        .expect("register rendering.invoke_headless/studio_bvh");
    reg.register(Box::new(BvhReferenceProvider::new()))
        .expect("register rendering.invoke_headless/bvh_reference");
}

fn render_params() -> Vec<ContractParameter> {
    vec![
        ContractParameter::uint_clamped("width", "Image width in pixels (clamped 4..=512)", 24, 4, 512),
        ContractParameter::uint_clamped(
            "height",
            "Image height in pixels (clamped 4..=512)",
            24,
            4,
            512,
        ),
        ContractParameter::uint_clamped(
            "samples_per_pixel",
            "Path-tracer samples per pixel (clamped 1..=64)",
            2,
            1,
            64,
        ),
        ContractParameter::uint_strict(
            "seed",
            "Deterministic u32 RNG seed",
            42,
            0,
            u64::from(u32::MAX),
        ),
        ContractParameter::string_opt(
            "output_uri",
            "Destination AssetDb URI for rendered HDR frame",
            "renders/stage6_cpu_rt.hdr",
        ),
    ]
}

/// Allowed `denoise_mode` values for the CPU RT providers (`none` keeps the raw beauty).
pub const DENOISE_MODES: &[&str] = &["none", "atrous", "oidn_cpu", "auto"];

fn cpu_rt_params() -> Vec<ContractParameter> {
    let mut params = render_params();
    params.push(ContractParameter::string_enum(
        "denoise_mode",
        "Post-trace HDR denoiser: none (raw beauty), atrous (built-in joint a-trous), \
         oidn_cpu (Intel OIDN 2.5.1 CPU, fails if unavailable), auto (workload-aware selector)",
        "none",
        DENOISE_MODES,
    ));
    params.push(ContractParameter::bool_opt(
        "sky_lighting",
        "Light the scene with the default sky gradient and sun (off keeps the unlit legacy scene)",
        false,
    ));
    params
}

/// Denoises the traced beauty with albedo/normal AOV guidance, returning the denoiser label.
///
/// `none` returns `None` and leaves the beauty untouched. `oidn_cpu` fails closed when OIDN
/// cannot be loaded; `auto` uses [`DenoiserSelector`] and may fall back to a-trous.
fn denoise_beauty(
    mode: &str,
    width: u32,
    height: u32,
    beauty: &[f32],
    albedo: &[f32],
    normal: &[f32],
) -> Result<Option<(&'static str, Vec<f32>)>, AgentError> {
    let (label, denoiser): (&'static str, Box<dyn ImageDenoiser>) = match mode {
        "none" => return Ok(None),
        "atrous" => ("atrous", Box::new(JointATrousDenoiser::default())),
        "oidn_cpu" => {
            let oidn = OidnDenoiser::discover(OidnConfig {
                device: OidnDevicePreference::Cpu,
                clean_aux: false,
                ..OidnConfig::default()
            })
            .map_err(|e| {
                AgentError::UnsupportedCapability(format!("denoise_mode=oidn_cpu: {e}"))
            })?;
            ("oidn_cpu", Box::new(oidn))
        }
        "auto" => {
            let workload = DenoiserWorkload {
                width,
                height,
                frame_count: 1,
                has_albedo: !albedo.is_empty(),
                has_normal: !normal.is_empty(),
                has_temporal_history: false,
                prefer_quality: true,
            };
            let oidn_config = OidnConfig {
                clean_aux: false,
                ..OidnConfig::default()
            };
            let (decision, denoiser) =
                DenoiserSelector::probe_runtime().select_and_build(workload, oidn_config);
            let label = match decision.backend {
                DenoiserBackendKind::JointATrous => "atrous",
                DenoiserBackendKind::OidnCpu => "oidn_cpu",
                DenoiserBackendKind::OidnCuda => "oidn_cuda",
            };
            (label, denoiser)
        }
        other => {
            return Err(AgentError::ValidationFailed(format!(
                "unknown denoise_mode `{other}` (expected one of {DENOISE_MODES:?})"
            )));
        }
    };
    let out = denoiser
        .denoise(&DenoiseInput {
            width,
            height,
            beauty_rgba32f: beauty,
            albedo: rgba_aov(albedo),
            normal: rgba_aov(normal),
            temporal_variance: None,
            prev_denoised_rgba32f: None,
        })
        .map_err(|e| AgentError::ValidationFailed(format!("denoise_mode={mode}: {e}")))?;
    Ok(Some((label, out.rgba32f)))
}

fn rgba_aov(data: &[f32]) -> Option<AovBuffer<'_>> {
    (!data.is_empty()).then_some(AovBuffer::rgba32f(data))
}

fn flatten_rgba(pixels: Option<&[[f32; 4]]>) -> Vec<f32> {
    pixels
        .unwrap_or(&[])
        .iter()
        .flat_map(|px| px.iter().copied())
        .collect()
}

pub struct CpuRtProvider {
    backend_id: &'static str,
    contract: CapabilityContract,
}

impl CpuRtProvider {
    pub fn new(backend_id: &'static str) -> Self {
        let contract = contract_from_registry(
            "rendering.invoke_headless",
            backend_id,
            &["trace_rt_scene"],
            cpu_rt_params(),
            OutputShapeSpec::backend_report(
                vec![
                    OutputFieldSpec::new("width", "f64", "Rendered image width"),
                    OutputFieldSpec::new("height", "f64", "Rendered image height"),
                    OutputFieldSpec::new("total_rays", "f64", "Total rays traced"),
                    OutputFieldSpec::new("build_ms", "f64", "BVH/TLAS build time (ms)"),
                    OutputFieldSpec::new("wall_ms", "f64", "Trace wall-clock time (ms)"),
                    OutputFieldSpec::new("triangle_count", "f64", "Scene triangle count"),
                ],
                vec![
                    OutputFieldSpec::new("active_backend", "string", "Resolved CPU RT backend label"),
                    OutputFieldSpec::new("sha256", "string", "SHA-256 of BSHDRF32 payload"),
                    OutputFieldSpec::new(
                        "denoiser",
                        "string",
                        "Denoiser applied to the beauty (none, atrous, oidn_cpu, oidn_cuda)",
                    ),
                ],
                true,
            ),
            &["reject_unknown_keys", "reject_wrong_types", "headless_only"],
        );
        Self {
            backend_id,
            contract,
        }
    }
}

impl CapabilityProvider for CpuRtProvider {
    fn capability_id(&self) -> &'static str {
        "rendering.invoke_headless"
    }

    fn backend_id(&self) -> &'static str {
        self.backend_id
    }

    fn contract(&self) -> &CapabilityContract {
        &self.contract
    }

    fn execute(&self, params: &ValidatedParams) -> Result<CapabilityOutcome, AgentError> {
        let mut temp = AgentSession::new(PolicyBudget::default());
        self.execute_in_session(&mut temp, true, params)
    }

    fn execute_in_session(
        &self,
        session: &mut AgentSession,
        dry_run: bool,
        params: &ValidatedParams,
    ) -> Result<CapabilityOutcome, AgentError> {
        let width = params.req_usize("width")? as u32;
        let height = params.req_usize("height")? as u32;
        let spp = params.req_usize("samples_per_pixel")? as u32;
        let seed = params.req_u64("seed")? as u32;
        let out_uri = params.req_str("output_uri")?;
        let denoise_mode = params.req_str("denoise_mode")?.to_ascii_lowercase();

        let requested = if self.backend_id == "embree4" {
            CpuRtBackend::Embree4
        } else {
            CpuRtBackend::BuiltinBvh
        };
        let (rt_scene, cam, mut env) = build_agent_rt_scene(session);
        if params.req_bool("sky_lighting")? {
            env.enabled = true;
            env.sun_enabled = true;
        }
        let accel = build_cpu_rt_accel(&rt_scene, requested)
            .map_err(|e| AgentError::UnsupportedCapability(e.to_string()))?;
        let opts = RtRenderOptions {
            params: RtRenderParams {
                width,
                height,
                samples_per_dispatch: spp,
                max_bounces: 4,
                base_seed: seed,
                readback_hdr: true,
                ..RtRenderParams::default()
            },
            output_aovs: true,
            readback_display: true,
            ..RtRenderOptions::default()
        };
        let rt_out =
            cpu_trace_with_accel(&rt_scene, accel.as_ref(), &cam, &env, None, None, &opts)
                .map_err(AgentError::ValidationFailed)?;
        let mut hdr_flat = flatten_rgba(rt_out.hdr_rgba32f.as_deref());
        let mut denoiser_label = "none";
        if denoise_mode != "none" {
            let albedo = flatten_rgba(rt_out.albedo_aov.as_deref());
            let normal = flatten_rgba(rt_out.normal_aov.as_deref());
            if let Some((label, denoised)) =
                denoise_beauty(&denoise_mode, width, height, &hdr_flat, &albedo, &normal)?
            {
                denoiser_label = label;
                hdr_flat = denoised;
            }
        }
        let encoded = encode_hdr_frame(width, height, &hdr_flat);
        let sha = sha256_hex(&encoded);
        if !dry_run {
            let mut meta = BTreeMap::new();
            meta.insert("engine".into(), accel.backend_label().to_string());
            meta.insert("sha256".into(), sha.clone());
            session
                .doc
                .db
                .upsert(out_uri, AssetKind::Texture, encoded, meta);
        }

        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.output_uri = Some(out_uri.to_string());
        out.metrics.insert("width".into(), f64::from(width));
        out.metrics.insert("height".into(), f64::from(height));
        out.metrics
            .insert("total_rays".into(), rt_out.total_rays as f64);
        out.metrics.insert("build_ms".into(), accel.build_ms());
        out.metrics.insert("wall_ms".into(), rt_out.wall_ms);
        out.metrics
            .insert("triangle_count".into(), accel.triangle_count() as f64);
        out.details
            .insert("active_backend".into(), accel.backend_label().to_string());
        out.details.insert("sha256".into(), sha);
        out.details
            .insert("denoiser".into(), denoiser_label.to_string());
        out.is_software_fallback = false;
        out.backend_label = format!("cpu:{}", accel.backend_label());
        Ok(out)
    }
}

pub struct BvhReferenceProvider {
    contract: CapabilityContract,
}

impl BvhReferenceProvider {
    pub fn new() -> Self {
        let contract = contract_from_registry(
            "rendering.invoke_headless",
            "bvh_reference",
            &["render_candidate"],
            render_params(),
            OutputShapeSpec::backend_report(
                vec![
                    OutputFieldSpec::new("width", "f64", "Rendered image width"),
                    OutputFieldSpec::new("height", "f64", "Rendered image height"),
                ],
                vec![
                    OutputFieldSpec::new("active_backend", "string", "BvhReference"),
                    OutputFieldSpec::new("sha256", "string", "SHA-256 of BSHDRF32 payload"),
                ],
                true,
            ),
            &["reject_unknown_keys", "reject_wrong_types", "headless_only"],
        );
        Self { contract }
    }
}

impl Default for BvhReferenceProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityProvider for BvhReferenceProvider {
    fn capability_id(&self) -> &'static str {
        "rendering.invoke_headless"
    }

    fn backend_id(&self) -> &'static str {
        "bvh_reference"
    }

    fn contract(&self) -> &CapabilityContract {
        &self.contract
    }

    fn execute(&self, params: &ValidatedParams) -> Result<CapabilityOutcome, AgentError> {
        let mut temp = AgentSession::new(PolicyBudget::default());
        self.execute_in_session(&mut temp, true, params)
    }

    fn execute_in_session(
        &self,
        session: &mut AgentSession,
        dry_run: bool,
        params: &ValidatedParams,
    ) -> Result<CapabilityOutcome, AgentError> {
        let width = params.req_usize("width")? as u32;
        let height = params.req_usize("height")? as u32;
        let spp = params.req_usize("samples_per_pixel")? as u32;
        let seed = params.req_u64("seed")?;
        let out_uri = params.req_str("output_uri")?;

        let scene = build_agent_pt_scene(session).map_err(AgentError::ValidationFailed)?;
        let rendered = render_candidate(
            &scene,
            RenderParams {
                width,
                height,
                spp,
                max_depth: 4,
                seed,
                allow_indirect: true,
            },
        );
        let hdr = encode_hdr_frame(width, height, &pack_vec3_rgba32f(&rendered.radiance));
        let sha = sha256_hex(&hdr);
        if !dry_run {
            session
                .doc
                .db
                .upsert(out_uri, AssetKind::Texture, hdr, BTreeMap::new());
        }

        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.output_uri = Some(out_uri.to_string());
        out.metrics.insert("width".into(), f64::from(width));
        out.metrics.insert("height".into(), f64::from(height));
        out.details
            .insert("active_backend".into(), "BvhReference".into());
        out.details.insert("sha256".into(), sha);
        out.is_software_fallback = false;
        out.backend_label = "cpu:BvhReference".into();
        Ok(out)
    }
}

pub(crate) fn push_rt_box(
    tris: &mut Vec<GpuRtTriangle>,
    center: [f32; 3],
    half_ext: [f32; 3],
    material_id: u32,
) {
    let [cx, cy, cz] = center;
    let [hx, hy, hz] = half_ext;
    let c = [
        [cx - hx, cy - hy, cz - hz],
        [cx + hx, cy - hy, cz - hz],
        [cx + hx, cy + hy, cz - hz],
        [cx - hx, cy + hy, cz - hz],
        [cx - hx, cy - hy, cz + hz],
        [cx + hx, cy - hy, cz + hz],
        [cx + hx, cy + hy, cz + hz],
        [cx - hx, cy + hy, cz + hz],
    ];
    let quads = [
        ([4, 5, 6, 7], [0.0, 0.0, 1.0]),
        ([1, 0, 3, 2], [0.0, 0.0, -1.0]),
        ([0, 4, 7, 3], [-1.0, 0.0, 0.0]),
        ([5, 1, 2, 6], [1.0, 0.0, 0.0]),
        ([7, 6, 2, 3], [0.0, 1.0, 0.0]),
        ([0, 1, 5, 4], [0.0, -1.0, 0.0]),
    ];
    for ([a, b, c_i, d], n) in quads {
        for (p0, p1, p2) in [(c[a], c[b], c[c_i]), (c[a], c[c_i], c[d])] {
            tris.push(GpuRtTriangle {
                p0,
                material_id,
                e1: [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]],
                light_id: INVALID_ID,
                e2: [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]],
                flags: 0,
                n0: n,
                tangent_sign: 1.0,
                n1: n,
                _pad1: 0,
                n2: n,
                _pad2: 0,
                t0: [1.0, 0.0, 0.0],
                _pad3: 0,
                t1: [1.0, 0.0, 0.0],
                _pad4: 0,
                t2: [1.0, 0.0, 0.0],
                _pad5: 0,
                uv0: [0.0, 0.0],
                uv1: [1.0, 0.0],
                uv2: [0.0, 1.0],
                _pad6: [0, 0],
            });
        }
    }
}

pub(crate) fn build_agent_rt_scene(session: &AgentSession) -> (RtScene, RtCamera, RtEnvironment) {
    let mut rt_scene = RtScene::default();
    rt_scene.materials.push(GpuRtMaterial {
        base_color: [0.35, 0.38, 0.42],
        roughness: 0.85,
        material_type: MAT_DIFFUSE,
        ..GpuRtMaterial::default()
    });
    push_rt_box(&mut rt_scene.triangles, [0.0, -0.05, 0.0], [12.0, 0.05, 12.0], 0);

    let mut look_target = [0.0_f32, 0.8, 0.0];
    let mut first = true;
    for (ent_id, ent) in session.entities() {
        let m = session.materials().get(ent_id);
        let mat = if let Some(mat) = m {
            GpuRtMaterial {
                base_color: [
                    mat.base_color[0] as f32,
                    mat.base_color[1] as f32,
                    mat.base_color[2] as f32,
                ],
                roughness: (mat.roughness as f32).max(0.05),
                metallic: mat.metallic as f32,
                material_type: MAT_DIFFUSE,
                ..GpuRtMaterial::default()
            }
        } else {
            GpuRtMaterial {
                base_color: [0.7, 0.72, 0.76],
                roughness: 0.5,
                material_type: MAT_DIFFUSE,
                ..GpuRtMaterial::default()
            }
        };
        let mat_idx = rt_scene.materials.len() as u32;
        rt_scene.materials.push(mat);
        push_rt_box(
            &mut rt_scene.triangles,
            [ent.pos[0] as f32, ent.pos[1] as f32, ent.pos[2] as f32],
            [
                (ent.scale[0] * 0.5) as f32,
                (ent.scale[1] * 0.5) as f32,
                (ent.scale[2] * 0.5) as f32,
            ],
            mat_idx,
        );
        if first {
            look_target = [ent.pos[0] as f32, ent.pos[1] as f32, ent.pos[2] as f32];
            first = false;
        }
    }

    let cam = RtCamera::look_at(
        [look_target[0], look_target[1] + 1.8, look_target[2] + 4.8],
        look_target,
        [0.0, 1.0, 0.0],
        45.0_f32.to_radians(),
        0.0,
        5.0,
    );
    let env = RtEnvironment::default();
    (rt_scene, cam, env)
}

pub(crate) fn push_pt_box(
    tris: &mut Vec<Triangle>,
    center: [f64; 3],
    half_ext: [f64; 3],
    material_id: u32,
) -> Result<(), String> {
    let [cx, cy, cz] = center;
    let [hx, hy, hz] = half_ext;
    let c = [
        PtVec3::new(cx - hx, cy - hy, cz - hz),
        PtVec3::new(cx + hx, cy - hy, cz - hz),
        PtVec3::new(cx + hx, cy + hy, cz - hz),
        PtVec3::new(cx - hx, cy + hy, cz - hz),
        PtVec3::new(cx - hx, cy - hy, cz + hz),
        PtVec3::new(cx + hx, cy - hy, cz + hz),
        PtVec3::new(cx + hx, cy + hy, cz + hz),
        PtVec3::new(cx - hx, cy + hy, cz + hz),
    ];
    let quads = [
        [4, 5, 6, 7],
        [1, 0, 3, 2],
        [0, 4, 7, 3],
        [5, 1, 2, 6],
        [7, 6, 2, 3],
        [0, 1, 5, 4],
    ];
    for [a, b, c_i, d] in quads {
        tris.push(
            Triangle::from_vertices_flat(c[a], c[b], c[c_i], material_id, 1.0e5)
                .map_err(|e| format!("{e:?}"))?,
        );
        tris.push(
            Triangle::from_vertices_flat(c[a], c[c_i], c[d], material_id, 1.0e5)
                .map_err(|e| format!("{e:?}"))?,
        );
    }
    Ok(())
}

pub(crate) fn build_box_pt_scene(
    center: [f64; 3],
    half_ext: [f64; 3],
    albedo: [f64; 3],
    roughness: f64,
    metallic: f64,
    cam_eye: [f64; 3],
) -> Result<PtScene, String> {
    let ground_mat =
        PbrMaterial::new(PtVec3::new(0.45, 0.48, 0.52), 0.0, 0.85, 0.5, PtVec3::ZERO)
            .map_err(|e| format!("{e:?}"))?;
    let box_mat = PbrMaterial::new(
        PtVec3::new(albedo[0], albedo[1], albedo[2]),
        metallic,
        roughness.max(0.05),
        1.0,
        PtVec3::ZERO,
    )
    .map_err(|e| format!("{e:?}"))?;

    let mut tris = Vec::new();
    push_pt_box(&mut tris, [0.0, -0.05, 0.0], [10.0, 0.05, 10.0], 0)?;
    push_pt_box(&mut tris, center, half_ext, 1)?;
    let bvh = Bvh::build(tris, 65_536, 1.0e5).map_err(|e| format!("{e:?}"))?;

    Ok(PtScene {
        camera: Camera {
            eye: PtVec3::new(cam_eye[0], cam_eye[1], cam_eye[2]),
            look_at: PtVec3::new(center[0], center[1], center[2]),
            up: PtVec3::new(0.0, 1.0, 0.0),
            fov_y_deg: 45.0,
        },
        materials: vec![ground_mat, box_mat],
        bvh,
        lights: Vec::new(),
        sun: Some(DirectionalLight {
            to_light: PtVec3::new(0.4, 0.8, 0.3),
            radiance: PtVec3::new(2.2, 2.1, 1.9),
        }),
        env_radiance: PtVec3::new(0.18, 0.24, 0.32),
    })
}

pub(crate) fn build_agent_pt_scene(session: &AgentSession) -> Result<PtScene, String> {
    let ground_mat =
        PbrMaterial::new(PtVec3::new(0.35, 0.38, 0.42), 0.0, 0.85, 0.5, PtVec3::ZERO)
            .map_err(|e| format!("{e:?}"))?;
    let mut materials = vec![ground_mat];
    let mut tris = Vec::new();
    push_pt_box(&mut tris, [0.0, -0.05, 0.0], [12.0, 0.05, 12.0], 0)?;

    let mut look_target = [0.0_f64, 0.8, 0.0];
    let mut first = true;
    for (ent_id, ent) in session.entities() {
        let mat = session.materials().get(ent_id);
        let pbr = if let Some(m) = mat {
            PbrMaterial::new(
                PtVec3::new(m.base_color[0], m.base_color[1], m.base_color[2]),
                m.metallic,
                m.roughness.max(0.05),
                1.0,
                PtVec3::ZERO,
            )
            .map_err(|e| format!("{e:?}"))?
        } else {
            PbrMaterial::new(PtVec3::new(0.7, 0.72, 0.76), 0.0, 0.5, 1.0, PtVec3::ZERO)
                .map_err(|e| format!("{e:?}"))?
        };
        let mat_idx = materials.len() as u32;
        materials.push(pbr);
        push_pt_box(
            &mut tris,
            ent.pos,
            [ent.scale[0] * 0.5, ent.scale[1] * 0.5, ent.scale[2] * 0.5],
            mat_idx,
        )?;
        if first {
            look_target = ent.pos;
            first = false;
        }
    }

    let sun = session
        .lights()
        .values()
        .next()
        .map(|l| DirectionalLight {
            to_light: PtVec3::new(
                -l.direction_or_pos[0],
                -l.direction_or_pos[1],
                -l.direction_or_pos[2],
            ),
            radiance: PtVec3::new(
                l.color_rgb[0] * l.intensity * 2.0,
                l.color_rgb[1] * l.intensity * 2.0,
                l.color_rgb[2] * l.intensity * 2.0,
            ),
        })
        .or(Some(DirectionalLight {
            to_light: PtVec3::new(0.4, 0.8, 0.3),
            radiance: PtVec3::new(2.0, 1.9, 1.8),
        }));

    let bvh = Bvh::build(tris, 65_536, 1.0e5).map_err(|e| format!("{e:?}"))?;
    Ok(PtScene {
        camera: Camera {
            eye: PtVec3::new(look_target[0], look_target[1] + 1.8, look_target[2] + 4.8),
            look_at: PtVec3::new(look_target[0], look_target[1], look_target[2]),
            up: PtVec3::new(0.0, 1.0, 0.0),
            fov_y_deg: 45.0,
        },
        materials,
        bvh,
        lights: Vec::new(),
        sun,
        env_radiance: PtVec3::new(0.20, 0.25, 0.35),
    })
}

pub(crate) fn pack_vec3_rgba32f(pixels: &[PtVec3]) -> Vec<f32> {
    let mut out = Vec::with_capacity(pixels.len() * 4);
    for p in pixels {
        out.push(p.x as f32);
        out.push(p.y as f32);
        out.push(p.z as f32);
        out.push(1.0);
    }
    out
}

pub(crate) fn encode_hdr_frame(width: u32, height: u32, rgba32f: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + rgba32f.len() * 4);
    out.extend_from_slice(HDR_FRAME_MAGIC);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    for &v in rgba32f {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

pub(crate) fn decode_hdr_frame(payload: &[u8]) -> Result<(u32, u32, Vec<f32>), AgentError> {
    if payload.len() < 16 || &payload[0..8] != HDR_FRAME_MAGIC {
        return Err(AgentError::ValidationFailed(
            "image payload missing BSHDRF32 header".to_string(),
        ));
    }
    let width = u32::from_le_bytes(payload[8..12].try_into().unwrap());
    let height = u32::from_le_bytes(payload[12..16].try_into().unwrap());
    let expected_floats = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| AgentError::ValidationFailed("image dimension overflow".to_string()))?;
    let expected_bytes = expected_floats
        .checked_mul(4)
        .ok_or_else(|| AgentError::ValidationFailed("image byte overflow".to_string()))?;
    let body = &payload[16..];
    if body.len() != expected_bytes {
        return Err(AgentError::ValidationFailed(format!(
            "HDR frame payload length {} != expected {expected_bytes}",
            body.len()
        )));
    }
    let mut out = Vec::with_capacity(expected_floats);
    for &chunk in body.as_chunks::<4>().0 {
        out.push(f32::from_le_bytes(chunk));
    }
    Ok((width, height, out))
}

#[cfg(test)]
mod denoise_mode_tests {
    use super::*;
    use agent_api::{JsonValue, ParamValue};

    fn params(provider: &CpuRtProvider, denoise_mode: Option<&str>) -> ValidatedParams {
        let mut raw = BTreeMap::new();
        raw.insert("width".to_string(), JsonValue::Int(20));
        raw.insert("height".to_string(), JsonValue::Int(12));
        raw.insert("samples_per_pixel".to_string(), JsonValue::Int(2));
        if let Some(mode) = denoise_mode {
            raw.insert(
                "denoise_mode".to_string(),
                JsonValue::String(mode.to_string()),
            );
        }
        provider.contract().validate(&raw).expect("valid params")
    }

    /// The pre-`denoise_mode` provider body, reproduced verbatim: trace and encode the raw beauty.
    fn legacy_encoded_frame(
        session: &AgentSession,
        width: u32,
        height: u32,
        spp: u32,
        seed: u32,
    ) -> Vec<u8> {
        let (rt_scene, cam, env) = build_agent_rt_scene(session);
        let accel = build_cpu_rt_accel(&rt_scene, CpuRtBackend::BuiltinBvh).expect("StudioBvh");
        let opts = RtRenderOptions {
            params: RtRenderParams {
                width,
                height,
                samples_per_dispatch: spp,
                max_bounces: 4,
                base_seed: seed,
                readback_hdr: true,
                ..RtRenderParams::default()
            },
            output_aovs: true,
            readback_display: true,
            ..RtRenderOptions::default()
        };
        let rt_out =
            cpu_trace_with_accel(&rt_scene, accel.as_ref(), &cam, &env, None, None, &opts).unwrap();
        let hdr_flat: Vec<f32> = rt_out
            .hdr_rgba32f
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .flat_map(|px| px.iter().copied())
            .collect();
        encode_hdr_frame(width, height, &hdr_flat)
    }

    #[test]
    fn default_denoise_mode_is_none_and_byte_identical_to_legacy_trace() {
        let provider = CpuRtProvider::new("studio_bvh");
        let defaulted = params(&provider, None);
        assert_eq!(
            defaulted.get("denoise_mode"),
            Some(&ParamValue::String("none".into()))
        );
        assert_eq!(defaulted.get("sky_lighting"), Some(&ParamValue::Bool(false)));

        let session = AgentSession::new(PolicyBudget::default());
        let expected = legacy_encoded_frame(&session, 20, 12, 2, 42);
        for p in [
            defaulted,
            params(&provider, Some("none")),
            params(&provider, Some("NONE")),
        ] {
            let mut s = AgentSession::new(PolicyBudget::default());
            let out = provider
                .execute_in_session(&mut s, false, &p)
                .expect("render");
            assert_eq!(out.details["denoiser"], "none");
            assert_eq!(out.details["sha256"], sha256_hex(&expected));
            let stored = s
                .doc
                .db
                .get_by_uri("renders/stage6_cpu_rt.hdr")
                .expect("stored frame");
            assert_eq!(
                *stored.payload, expected,
                "denoise_mode=none must keep the raw frame bytes"
            );
        }
    }

    #[test]
    fn denoise_mode_rejects_unknown_values_at_validation() {
        let provider = CpuRtProvider::new("studio_bvh");
        let mut raw = BTreeMap::new();
        raw.insert(
            "denoise_mode".to_string(),
            JsonValue::String("bilateral".into()),
        );
        assert!(provider.contract().validate(&raw).is_err());
    }
}
