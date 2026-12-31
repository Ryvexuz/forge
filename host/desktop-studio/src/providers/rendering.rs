//! `rendering.invoke_headless` providers (`embree4`, `studio_bvh`, `bvh_reference`) + scene/HDR helpers.

use std::collections::BTreeMap;

use agent_api::{
    AgentError, AgentSession, CapabilityContract, CapabilityOutcome, CapabilityProvider,
    ConfiguredMaterial, ContractParameter, LightKind, OutputFieldSpec, OutputShapeSpec,
    PolicyBudget, ProviderRegistry, ValidatedParams, headless::check_render_target,
};
use asset_db::{AssetKind, sha256_hex};
use foundation::quat::DQuat;
use gpu::rt_types::{
    GpuAddressMode, GpuRtMaterial, GpuTextureDesc, GpuTextureFilter, GpuTextureFormat, INVALID_ID,
    MAT_DIFFUSE, MAT_METALLIC_ROUGHNESS, RtCamera, RtEnvironment, RtRenderOptions, RtRenderParams,
    RtScene,
};
use mediaio::denoise::{
    AovBuffer, DenoiseInput, DenoiserBackendKind, DenoiserSelector, DenoiserWorkload,
    ImageDenoiser, JointATrousDenoiser, OidnConfig, OidnDenoiser, OidnDevicePreference,
};
use mediaio::{limits::DecodeLimits, png::decode_png_raw, visual_eval::srgb_to_linear};
use path_tracer::bvh::{Bvh, Triangle};
use path_tracer::cpu_rt::{cpu_trace_with_accel, rays_expected};
use path_tracer::embree_rt::{CpuRtBackend, build_cpu_rt_accel};
use path_tracer::integrator::{RenderParams, render_candidate};
use path_tracer::material::PbrMaterial;
use path_tracer::math::{Vec3 as PtVec3, Vec3Ext};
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
        "Add the sky gradient and, if unconfigured, a default sun (off keeps an unconfigured scene unlit)",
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
        check_render_target(session, out_uri)?;
        let denoise_mode = params.req_str("denoise_mode")?.to_ascii_lowercase();

        let requested = if self.backend_id == "embree4" {
            CpuRtBackend::Embree4
        } else {
            CpuRtBackend::BuiltinBvh
        };
        let (rt_scene, cam, mut env) =
            build_agent_rt_scene(session).map_err(AgentError::ValidationFailed)?;
        if params.req_bool("sky_lighting")? {
            env.enabled = true;
            env.sun_enabled = true;
        }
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
        let accel = build_cpu_rt_accel(&rt_scene, requested, rays_expected(&opts.params))
            .map_err(|e| AgentError::UnsupportedCapability(e.to_string()))?;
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
        check_render_target(session, out_uri)?;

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

const MAX_PT_TRIANGLES: usize = 65_536;
const MAX_COORD: f64 = 1.0e5;
type Faces = [[PtVec3; 4]; 6];

struct SceneBox<'a> {
    center: [f64; 3],
    faces: Faces,
    material: Option<&'a ConfiguredMaterial>,
}

fn box_faces(center: [f64; 3], half: [f64; 3], rotation: DQuat) -> Faces {
    let [x, y, z] = half;
    let corners = [
        [-x, -y, -z],
        [x, -y, -z],
        [x, y, -z],
        [-x, y, -z],
        [-x, -y, z],
        [x, -y, z],
        [x, y, z],
        [-x, y, z],
    ]
    .map(|v| PtVec3::from_array(center) + rotation.rotate_vec(PtVec3::from_array(v)));
    // Each outward-facing quad runs bottom left, bottom right, top right, top left.
    [
        [4, 5, 6, 7],
        [1, 0, 3, 2],
        [0, 4, 7, 3],
        [5, 1, 2, 6],
        [7, 6, 2, 3],
        [0, 1, 5, 4],
    ]
    .map(|face| face.map(|i| corners[i]))
}

fn visible_boxes(session: &AgentSession) -> Result<Vec<SceneBox<'_>>, String> {
    let mut boxes = Vec::new();
    for (id, entity) in session.entities() {
        let record = session
            .doc
            .db
            .get(entity.asset_id)
            .ok_or_else(|| format!("missing scene asset for '{id}'"))?;
        // Level-builder CAD and marker entities predate ConfigureScene. They
        // have no Euler or visibility fields and retain their original pose.
        let rotation = if record.uri == format!("scene://entities/{id}") {
            if record.kind != AssetKind::Scene {
                return Err(format!("invalid scene asset for '{id}'"));
            }
            match record.metadata.get("visible").map(String::as_str) {
                Some("false") => continue,
                Some("true") => {}
                _ => return Err(format!("invalid visibility for '{id}'")),
            }
            // Old v1 records kept the rotation only in the final payload fields.
            let angles = record
                .metadata
                .get("rotation_deg")
                .map(String::as_str)
                .or_else(|| {
                    let text = std::str::from_utf8(&record.payload).ok()?;
                    text.rsplit_once(";rot=")?
                        .1
                        .split_once(";visible=")
                        .map(|(xyz, _)| xyz)
                })
                .ok_or_else(|| format!("missing rotation_deg for '{id}'"))?;
            let mut fields = angles.split(',');
            let mut xyz = [0.; 3];
            for value in &mut xyz {
                let degrees = fields
                    .next()
                    .and_then(|v| v.parse::<f64>().ok())
                    .filter(|angle| angle.is_finite())
                    .ok_or_else(|| format!("invalid rotation_deg for '{id}'"))?;
                *value = (degrees % 360.0).to_radians();
            }
            if fields.next().is_some() {
                return Err(format!("invalid rotation_deg for '{id}'"));
            }
            DQuat::from_euler_xyz(xyz[0], xyz[1], xyz[2])
        } else {
            DQuat::IDENTITY
        };
        let material = session.materials().get(id);
        if material.is_some_and(|m| m.base_color[3] != 1.0) {
            return Err(format!(
                "headless boxes require opaque base_color alpha for '{id}'"
            ));
        }
        let faces = box_faces(entity.pos, entity.scale.map(|s| s * 0.5), rotation);
        if faces.iter().flatten().any(|point| {
            point
                .to_array()
                .iter()
                .any(|x| !x.is_finite() || x.abs() > MAX_COORD)
        }) {
            return Err(format!(
                "scene coordinates for '{id}' exceed renderer bounds"
            ));
        }
        boxes.push(SceneBox {
            center: entity.pos,
            faces,
            material,
        });
    }
    Ok(boxes)
}

fn configured_sun(session: &AgentSession) -> Result<Option<DirectionalLight>, String> {
    let Some(light) = session.lights().values().next() else {
        return Ok(None);
    };
    if session.lights().len() != 1 {
        return Err(format!(
            "headless renderer supports one directional light, received {} lights",
            session.lights().len()
        ));
    }
    if light.light_type != LightKind::Directional || light.environment_hdri_uri.is_some() {
        return Err(format!(
            "headless renderer supports one directional light without an HDRI, received '{}' ({})",
            light.light_id,
            light.light_type.as_str()
        ));
    }
    let to_light = (-PtVec3::from_array(light.direction_or_pos))
        .normalize_checked()
        .ok_or("directional light has no usable direction")?;
    let radiance = PtVec3::from_array(light.color_rgb.map(|value| value * light.intensity * 2.0));
    if radiance.to_array().iter().any(|&x| !(x as f32).is_finite()) {
        return Err("directional light radiance exceeds the HDR frame range".into());
    }
    Ok(Some(DirectionalLight { to_light, radiance }))
}

struct Albedo {
    width: u32,
    height: u32,
    pixels: Vec<[f32; 4]>,
}

/// Decode the current texture revision from the session. Both renderers use
/// straight, opaque, linear albedo and a top-left image origin.
fn read_albedo(session: &AgentSession, uri: &str, max_texels: usize) -> Result<Albedo, String> {
    let record = session
        .doc
        .db
        .get_by_uri(uri)
        .ok_or_else(|| format!("missing albedo texture '{uri}'"))?;
    if record.kind != AssetKind::Texture {
        return Err(format!("albedo '{uri}' is not a texture"));
    }
    let mut limits = DecodeLimits::standard_4k();
    limits.max_pixels = limits
        .max_pixels
        .min(max_texels as u64)
        .min((limits.max_bytes / size_of::<[f32; 4]>()) as u64);
    let data = record.payload.as_slice();
    let (width, height, pixels) = if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        let image =
            decode_png_raw(data, &limits).map_err(|e| format!("albedo PNG '{uri}': {e}"))?;
        let rgba = image
            .to_rgba16()
            .map_err(|e| format!("albedo PNG '{uri}': {e}"))?;
        let linear = |v: u16| srgb_to_linear(f32::from(v) / 65535.);
        let pixels = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&[r, g, b, a]| [linear(r), linear(g), linear(b), f32::from(a) / 65535.])
            .collect::<Vec<_>>();
        (image.width, image.height, pixels)
    } else if data.starts_with(HDR_FRAME_MAGIC) && data.len() >= 16 {
        let width = u32::from_le_bytes(data[8..12].try_into().unwrap());
        let height = u32::from_le_bytes(data[12..16].try_into().unwrap());
        limits
            .check_dimensions(width, height, 16)
            .map_err(|e| format!("albedo '{uri}': {e}"))?;
        let (_, _, rgba) = decode_hdr_frame(data).map_err(|e| format!("albedo '{uri}': {e}"))?;
        (width, height, rgba.as_chunks::<4>().0.to_vec())
    } else {
        return Err(format!(
            "unsupported albedo texture '{uri}', expected PNG or BSHDRF32"
        ));
    };
    if pixels
        .iter()
        .any(|p| p[3] != 1.0 || p[..3].iter().any(|v| !(0.0..=1.0).contains(v)))
    {
        return Err(format!(
            "albedo '{uri}' requires opaque pixels and finite RGB in [0, 1]"
        ));
    }
    Ok(Albedo {
        width,
        height,
        pixels,
    })
}

fn push_rt_faces(scene: &mut RtScene, faces: Faces, material_id: u32) -> Result<(), String> {
    for quad in faces {
        let [a, b, c, d] = quad.map(|v| v.to_array().map(|x| x as f32));
        let [p, q, r, s] = [a, b, c, d].map(foundation::vec::Vec3::from_array);
        if (q - p).cross(r - p).length_sq() == 0. || (r - p).cross(s - p).length_sq() == 0. {
            return Err("box face collapses at CPU RT precision".into());
        }
        scene.add_quad_with_uvs(
            a,
            b,
            c,
            d,
            [0., 1.],
            [1., 1.],
            [1., 0.],
            [0., 0.],
            material_id,
        );
    }
    Ok(())
}

pub(crate) fn build_agent_rt_scene(
    session: &AgentSession,
) -> Result<(RtScene, RtCamera, RtEnvironment), String> {
    let mut env = RtEnvironment::default();
    if let Some(sun) = configured_sun(session)? {
        env.sun_enabled = true;
        env.sun_dir = sun.to_light.to_array().map(|v| v as f32);
        // The CPU tracer integrates a finite sun disk. Convert directional
        // irradiance to disk radiance so changing the aperture preserves energy.
        let omega = std::f32::consts::TAU * (1. - env.sun_half_angle_rad.cos());
        env.sun_radiance = sun.radiance.to_array().map(|v| v as f32 / omega);
        if env.sun_radiance.iter().any(|v| !v.is_finite()) {
            return Err("directional light exceeds CPU RT radiance range".into());
        }
    }
    let mut rt_scene = RtScene::default();
    rt_scene.materials.push(GpuRtMaterial {
        base_color: [0.35, 0.38, 0.42],
        roughness: 0.85,
        material_type: MAT_DIFFUSE,
        ..GpuRtMaterial::default()
    });
    push_rt_faces(
        &mut rt_scene,
        box_faces([0., -0.05, 0.], [12., 0.05, 12.], DQuat::IDENTITY),
        0,
    )?;
    let boxes = visible_boxes(session)?;
    let look_target = boxes
        .first()
        .map_or([0.0_f32, 0.8, 0.0], |b| b.center.map(|v| v as f32));
    let mut textures = BTreeMap::new();
    let mut remaining_texels = DecodeLimits::standard_4k().max_bytes / size_of::<[f32; 4]>();
    for object in boxes {
        let mat = if let Some(m) = object.material {
            let albedo_tex = if let Some(uri) = m.albedo_texture_uri.as_deref() {
                if let Some(&id) = textures.get(uri) {
                    id
                } else {
                    let image = read_albedo(session, uri, remaining_texels)?;
                    remaining_texels -= image.pixels.len();
                    let id = rt_scene
                        .add_texture_rgba32f(
                            GpuTextureDesc {
                                width: image.width,
                                height: image.height,
                                format: GpuTextureFormat::Rgba32Float,
                                filter: GpuTextureFilter::Nearest,
                                address_u: GpuAddressMode::Clamp,
                                address_v: GpuAddressMode::Clamp,
                                generate_mipmaps: false,
                            },
                            &image.pixels,
                        )
                        .map_err(|e| format!("albedo '{uri}': {e}"))?;
                    textures.insert(uri, id);
                    id
                }
            } else {
                INVALID_ID
            };
            GpuRtMaterial {
                base_color: [
                    m.base_color[0] as f32,
                    m.base_color[1] as f32,
                    m.base_color[2] as f32,
                ],
                roughness: m.roughness as f32,
                metallic: m.metallic as f32,
                material_type: MAT_METALLIC_ROUGHNESS,
                albedo_tex,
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
        let mat_idx = rt_scene.add_material(mat);
        push_rt_faces(&mut rt_scene, object.faces, mat_idx)?;
    }
    let cam = RtCamera::look_at(
        [look_target[0], look_target[1] + 1.8, look_target[2] + 4.8],
        look_target,
        [0.0, 1.0, 0.0],
        45.0_f32.to_radians(),
        0.0,
        5.0,
    );
    Ok((rt_scene, cam, env))
}

fn push_pt_quad(
    tris: &mut Vec<Triangle>,
    [a, b, c, d]: [PtVec3; 4],
    material_id: u32,
) -> Result<(), String> {
    for [p, q, r] in [[a, b, c], [a, c, d]] {
        tris.push(
            Triangle::from_vertices_flat(p, q, r, material_id, MAX_COORD)
                .map_err(|e| e.to_string())?,
        );
    }
    Ok(())
}

pub(crate) fn push_pt_box(
    tris: &mut Vec<Triangle>,
    center: [f64; 3],
    half_ext: [f64; 3],
    material_id: u32,
) -> Result<(), String> {
    for quad in box_faces(center, half_ext, DQuat::IDENTITY) {
        push_pt_quad(tris, quad, material_id)?;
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

/// The reference BVH stores a constant material per triangle. Split each
/// planar face along texel boundaries to implement the same nearest sampling
/// as the CPU atlas. Keep the original box surface, winding and normals. The
/// existing BVH triangle budget is checked before decoding or allocating.
fn push_textured_box(
    session: &AgentSession,
    uri: &str,
    faces: Faces,
    base: PbrMaterial,
    materials: &mut Vec<PbrMaterial>,
    tris: &mut Vec<Triangle>,
) -> Result<(), String> {
    let remaining = MAX_PT_TRIANGLES.saturating_sub(tris.len()) / 12;
    let image = read_albedo(session, uri, remaining)
        .map_err(|err| format!("reference renderer ({MAX_PT_TRIANGLES} triangles): {err}"))?;
    for (index, pixel) in image.pixels.iter().enumerate() {
        let material = materials.len() as u32;
        let color = PtVec3::new(pixel[0] as f64, pixel[1] as f64, pixel[2] as f64);
        materials.push(PbrMaterial {
            base_color: base.base_color * color,
            ..base
        });
        let x = index as u32 % image.width;
        let y = index as u32 / image.width;
        let u0 = f64::from(x) / f64::from(image.width);
        let u1 = f64::from(x + 1) / f64::from(image.width);
        let v0 = 1.0 - f64::from(y + 1) / f64::from(image.height);
        let v1 = 1.0 - f64::from(y) / f64::from(image.height);
        for &[a, b, _, d] in &faces {
            let at = |u: f64, v: f64| a + (b - a) * u + (d - a) * v;
            push_pt_quad(
                tris,
                [at(u0, v0), at(u1, v0), at(u1, v1), at(u0, v1)],
                material,
            )?;
        }
    }
    Ok(())
}

pub(crate) fn build_agent_pt_scene(session: &AgentSession) -> Result<PtScene, String> {
    let sun = configured_sun(session)?.or(Some(DirectionalLight {
        to_light: PtVec3::new(0.4, 0.8, 0.3),
        radiance: PtVec3::new(2.0, 1.9, 1.8),
    }));
    let ground_mat = PbrMaterial::new(PtVec3::new(0.35, 0.38, 0.42), 0.0, 0.85, 0.5, PtVec3::ZERO)
        .map_err(|e| format!("{e:?}"))?;
    let mut materials = vec![ground_mat];
    let mut tris = Vec::new();
    push_pt_box(&mut tris, [0.0, -0.05, 0.0], [12.0, 0.05, 12.0], 0)?;

    let boxes = visible_boxes(session)?;
    let look_target = boxes.first().map_or([0.0, 0.8, 0.0], |b| b.center);
    for object in boxes {
        let pbr = if let Some(m) = object.material {
            PbrMaterial::new(
                PtVec3::new(m.base_color[0], m.base_color[1], m.base_color[2]),
                m.metallic,
                m.roughness,
                1.0,
                PtVec3::ZERO,
            )
        } else {
            PbrMaterial::new(PtVec3::new(0.7, 0.72, 0.76), 0.0, 0.5, 1.0, PtVec3::ZERO)
        }
        .map_err(|e| e.to_string())?;
        if let Some(uri) = object
            .material
            .and_then(|m| m.albedo_texture_uri.as_deref())
        {
            push_textured_box(session, uri, object.faces, pbr, &mut materials, &mut tris)?;
        } else {
            let mat_idx = materials.len() as u32;
            materials.push(pbr);
            for quad in object.faces {
                push_pt_quad(&mut tris, quad, mat_idx)?;
            }
        }
    }
    let bvh = Bvh::build(tris, MAX_PT_TRIANGLES, MAX_COORD).map_err(|e| format!("{e:?}"))?;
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
        let (rt_scene, cam, env) = build_agent_rt_scene(session).expect("legacy scene");
        let accel = build_cpu_rt_accel(&rt_scene, CpuRtBackend::BuiltinBvh, u64::MAX).expect("StudioBvh");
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
