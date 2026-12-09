//! Unified OpenUSD (`UsdRenderScene`) & Character Bundle (`BSCHAR01`) bridge to
//! `gpu::compute_rt::GpuPathTracer` + deterministic CPU reference + OCIO ACES 2.0 / Khronos.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;

use gpu::compute_rt::{
    GpuPathTracer, GpuRtMaterial, RtCamera, RtEnvironment, RtRenderParams, RtScene,
    RtToneMapMode, cpu_trace_scene,
};
use scene::character::{CharacterBundle, MaterialKind, MaterialSpec};
use scene::openusd_bridge::UsdLoadOptions;
use scene::usd_backend::{
    PureRustUsdBackend, UsdBackend, UsdLightKind, UsdMaterialSpec, UsdRenderScene,
};

use crate::camera::ThinLensCamera;
use crate::color_pipeline::{
    Aces2ColorContext, ColorPipeline, apply_khronos_hdr_to_rgba8_parallel,
    bake_khronos_gpu_lut3d, peak_rss_mib,
};
use crate::env::EnvironmentMap;
use crate::hair::sigma_a_from_melanin;
use crate::hash::sha256_hex;
use crate::math::Vec3;
use crate::texture::srgb_to_linear_f64;

/// Execution backend selectable via CLI and library API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderBackend {
    Gpu,
    Cpu,
}

impl RenderBackend {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gpu => "gpu",
            Self::Cpu => "cpu",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "gpu" | "wgpu" => Ok(Self::Gpu),
            "cpu" | "ref" | "reference" => Ok(Self::Cpu),
            other => Err(format!("unknown --backend `{other}` (expected gpu or cpu)")),
        }
    }
}

/// Converted scene ready for both `GpuPathTracer` and `cpu_trace_scene`.
#[derive(Debug, Clone)]
pub struct PreparedRtScene {
    pub rt_scene: RtScene,
    pub camera: ThinLensCamera,
    pub env: RtEnvironment,
    pub hdri_dome: Option<EnvironmentMap>,
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
    pub triangle_count: usize,
    pub authored_camera_count: usize,
    pub authored_light_count: usize,
    pub active_light_count: usize,
    pub up_axis: String,
    pub scene_scale: f64,
}

/// Parameters for executing a unified GPU or CPU render pass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtJobParams {
    pub width: u32,
    pub height: u32,
    pub spp: u32,
    pub max_bounces: u32,
    pub seed: u32,
    pub exposure_scale: f32,
    pub backend: RenderBackend,
    pub color_pipeline: ColorPipeline,
}

impl Default for RtJobParams {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            spp: 16,
            max_bounces: 5,
            seed: 1,
            exposure_scale: 1.0,
            backend: RenderBackend::Gpu,
            color_pipeline: ColorPipeline::OcioAces2,
        }
    }
}

/// Complete output + deterministic telemetry from a GPU or CPU render pass.
#[derive(Debug, Clone)]
pub struct RtJobOutput {
    pub width: u32,
    pub height: u32,
    pub spp: u32,
    pub backend: RenderBackend,
    pub adapter_name: String,
    pub color_pipeline: ColorPipeline,
    pub triangle_count: usize,
    pub total_rays: u64,
    pub wall_ms: f64,
    pub mrays_per_sec: f64,
    pub peak_rss_mib: f64,
    pub output_sha256: String,
    pub camera_count: usize,
    pub light_count: usize,
    pub display_rgba8: Vec<u8>,
    pub hdr_rgba32f: Vec<[f32; 4]>,
}

impl RtJobOutput {
    /// Formats a deterministic machine-readable JSON telemetry report.
    #[must_use]
    pub fn to_json_report(&self, extra_fields: &[(&str, String)]) -> String {
        let mut s = String::with_capacity(512);
        let _ = writeln!(s, "{{");
        let _ = writeln!(s, "  \"backend\": \"{}\",", json_escape(self.backend.as_str()));
        let _ = writeln!(s, "  \"adapter\": \"{}\",", json_escape(&self.adapter_name));
        let _ = writeln!(
            s,
            "  \"color_pipeline\": \"{}\",",
            json_escape(self.color_pipeline.as_str())
        );
        let _ = writeln!(s, "  \"width\": {},", self.width);
        let _ = writeln!(s, "  \"height\": {},", self.height);
        let _ = writeln!(s, "  \"spp\": {},", self.spp);
        let _ = writeln!(s, "  \"triangles\": {},", self.triangle_count);
        let _ = writeln!(s, "  \"rays\": {},", self.total_rays);
        let _ = writeln!(s, "  \"mrays_per_sec\": {:.6},", self.mrays_per_sec);
        let _ = writeln!(s, "  \"wall_ms\": {:.3},", self.wall_ms);
        let _ = writeln!(s, "  \"peak_rss_mib\": {:.3},", self.peak_rss_mib);
        let _ = writeln!(s, "  \"output_sha256\": \"{}\",", json_escape(&self.output_sha256));
        let _ = writeln!(s, "  \"camera_count\": {},", self.camera_count);
        let comma = if extra_fields.is_empty() { "" } else { "," };
        let _ = writeln!(s, "  \"light_count\": {}{comma}", self.light_count);
        for (idx, (k, v)) in extra_fields.iter().enumerate() {
            let tail = if idx + 1 < extra_fields.len() { "," } else { "" };
            let _ = writeln!(s, "  \"{}\": {v}{tail}", json_escape(k));
        }
        let _ = writeln!(s, "}}");
        s
    }
}

fn json_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

impl PreparedRtScene {
    /// Loads a `.usd`, `.usda`, `.usdc`, or `.usdz` stage via `PureRustUsdBackend` (`dyn UsdBackend`).
    pub fn load_usd(path: &Path, options: &UsdLoadOptions) -> Result<Self, String> {
        let backend: &dyn UsdBackend = &PureRustUsdBackend::new(false);
        let usd_scene = backend
            .load_render_scene(path, options)
            .map_err(|e| format!("failed to load USD {}: {e}", path.display()))?;
        Self::from_usd_render_scene(&usd_scene)
    }

    /// Converts a composed [`UsdRenderScene`] into a BVH-accelerated [`RtScene`] + physical camera + lights.
    pub fn from_usd_render_scene(usd: &UsdRenderScene) -> Result<Self, String> {
        let up_axis_str = usd.metrics.up_axis.clone().unwrap_or_else(|| "Y".to_owned());
        let up_axis_z = up_axis_str.eq_ignore_ascii_case("Z");

        // Compute raw world-space bounds across visible meshes to detect cm-scale USD stages
        // (e.g. Pixar Kitchen_set.usd uses centimeters without authored metersPerUnit).
        let mut raw_min = [f64::INFINITY; 3];
        let mut raw_max = [f64::NEG_INFINITY; 3];
        for mesh in &usd.meshes {
            if !mesh.visible {
                continue;
            }
            let m = &mesh.world_transform_f64;
            for &pt in &mesh.points {
                let wp = xform_point(m, pt);
                let yp = map_up(wp, up_axis_z);
                for c in 0..3 {
                    if yp[c].is_finite() {
                        raw_min[c] = raw_min[c].min(yp[c]);
                        raw_max[c] = raw_max[c].max(yp[c]);
                    }
                }
            }
        }
        let raw_extent = if raw_min[0].is_finite() {
            (raw_max[0] - raw_min[0])
                .max(raw_max[1] - raw_min[1])
                .max(raw_max[2] - raw_min[2])
        } else {
            1.0
        };
        let scene_scale = match usd.metrics.meters_per_unit {
            Some(m) if m.is_finite() && m > 0.0 => m,
            _ if raw_extent > 50.0 => 0.01,
            _ => 1.0,
        };

        let mut rt_scene = RtScene::new();
        let mut mat_map: HashMap<String, u32> = HashMap::with_capacity(usd.materials.len());
        for mat in &usd.materials {
            let gpu_mat = convert_usd_material(mat);
            let id = rt_scene.add_material(gpu_mat);
            mat_map.insert(mat.path.clone(), id);
        }
        let default_mat_id = rt_scene.add_material(GpuRtMaterial::metallic_roughness(
            [0.72, 0.70, 0.67],
            0.0,
            0.55,
        ));
        let mut prim_mat_cache: HashMap<String, u32> = HashMap::new();

        let mut bmin = [f32::INFINITY; 3];
        let mut bmax = [f32::NEG_INFINITY; 3];
        let mut ceiling_light_centers: Vec<[f32; 3]> = Vec::new();

        for mesh in &usd.meshes {
            if !mesh.visible || mesh.points.is_empty() || mesh.triangle_indices.len() < 3 {
                continue;
            }
            let mat_id = if let Some(ref mp) = mesh.material_path
                && let Some(&id) = mat_map.get(mp)
            {
                id
            } else if let Some(&cached) = prim_mat_cache.get(&mesh.path) {
                cached
            } else {
                let heuristic = infer_material_from_prim_path(&mesh.path);
                let id = rt_scene.add_material(heuristic);
                prim_mat_cache.insert(mesh.path.clone(), id);
                id
            };

            let m = &mesh.world_transform_f64;
            let det3 = mat3_det(m);
            let flip_winding = (det3 < 0.0) ^ mesh.orientation.eq_ignore_ascii_case("leftHanded");
            let normal_m = mat3_cofactor_transpose(m);
            let has_corner_normals = mesh.triangle_corner_normals.len() == mesh.triangle_indices.len();

            let mut mesh_center = [0.0_f64; 3];
            let mut mesh_vcount = 0_usize;

            let tri_count = mesh.triangle_indices.len() / 3;
            for ti in 0..tri_count {
                let base = ti * 3;
                let i0 = mesh.triangle_indices[base] as usize;
                let (i1, i2, c1, c2) = if flip_winding {
                    (
                        mesh.triangle_indices[base + 2] as usize,
                        mesh.triangle_indices[base + 1] as usize,
                        base + 2,
                        base + 1,
                    )
                } else {
                    (
                        mesh.triangle_indices[base + 1] as usize,
                        mesh.triangle_indices[base + 2] as usize,
                        base + 1,
                        base + 2,
                    )
                };
                if i0 >= mesh.points.len() || i1 >= mesh.points.len() || i2 >= mesh.points.len() {
                    continue;
                }
                let p0 = scale_map_up(xform_point(m, mesh.points[i0]), up_axis_z, scene_scale);
                let p1 = scale_map_up(xform_point(m, mesh.points[i1]), up_axis_z, scene_scale);
                let p2 = scale_map_up(xform_point(m, mesh.points[i2]), up_axis_z, scene_scale);
                if !all_finite3(p0) || !all_finite3(p1) || !all_finite3(p2) {
                    continue;
                }
                let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
                let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
                let area_vec = cross_f32(e1, e2);
                if dot_f32(area_vec, area_vec) <= 1e-18 {
                    continue;
                }
                let geom_n = normalize_f32(area_vec);

                let (n0, n1, n2) = if has_corner_normals {
                    let xn = |idx: usize| -> [f32; 3] {
                        let raw = mesh.triangle_corner_normals[idx];
                        let tn = xform_dir(&normal_m, raw);
                        let mn = map_up(tn, up_axis_z);
                        let f = [mn[0] as f32, mn[1] as f32, mn[2] as f32];
                        if det3 < 0.0 {
                            normalize_or([-f[0], -f[1], -f[2]], geom_n)
                        } else {
                            normalize_or(f, geom_n)
                        }
                    };
                    (xn(base), xn(c1), xn(c2))
                } else {
                    (geom_n, geom_n, geom_n)
                };

                rt_scene.add_triangle_with_normals(p0, p1, p2, n0, n1, n2, mat_id);
                for p in [p0, p1, p2] {
                    for c in 0..3 {
                        bmin[c] = bmin[c].min(p[c]);
                        bmax[c] = bmax[c].max(p[c]);
                    }
                    mesh_center[0] += f64::from(p[0]);
                    mesh_center[1] += f64::from(p[1]);
                    mesh_center[2] += f64::from(p[2]);
                    mesh_vcount += 1;
                }
            }

            if mesh_vcount > 0 && mesh.path.to_ascii_lowercase().contains("ceilinglight") {
                let inv = 1.0 / (mesh_vcount as f64);
                ceiling_light_centers.push([
                    (mesh_center[0] * inv) as f32,
                    (mesh_center[1] * inv) as f32,
                    (mesh_center[2] * inv) as f32,
                ]);
            }
        }

        if rt_scene.triangles.is_empty() {
            return Err("USD stage produced zero visible valid triangles".into());
        }
        if !bmin[0].is_finite() {
            bmin = [-1.0, -1.0, -1.0];
            bmax = [1.0, 1.0, 1.0];
        }

        // Convert authored UsdLux lights
        let mut env = RtEnvironment::default();
        let mut hdri_dome: Option<EnvironmentMap> = None;
        let mut authored_area_lights = 0_usize;

        for light in &usd.lights {
            if !light.visible {
                continue;
            }
            let rad = light.effective_radiance();
            let rad_clamped = [rad[0].max(0.0), rad[1].max(0.0), rad[2].max(0.0)];
            match &light.kind {
                UsdLightKind::RectLight { width, height, .. } => {
                    let hw = f64::from(*width).abs().max(0.02) * 0.5;
                    let hh = f64::from(*height).abs().max(0.02) * 0.5;
                    let m = &light.world_transform_f64;
                    let c0 = scale_map_up(xform_point(m, [-hw as f32, -hh as f32, 0.0]), up_axis_z, scene_scale);
                    let c1 = scale_map_up(xform_point(m, [hw as f32, -hh as f32, 0.0]), up_axis_z, scene_scale);
                    let c2 = scale_map_up(xform_point(m, [hw as f32, hh as f32, 0.0]), up_axis_z, scene_scale);
                    let c3 = scale_map_up(xform_point(m, [-hw as f32, hh as f32, 0.0]), up_axis_z, scene_scale);
                    let area_scale = if light.normalize {
                        1.0 / (4.0 * hw * hh * scene_scale * scene_scale).max(1e-4) as f32
                    } else {
                        1.0
                    };
                    let emit_mat = rt_scene.add_material(GpuRtMaterial::emissive([
                        rad_clamped[0] * area_scale,
                        rad_clamped[1] * area_scale,
                        rad_clamped[2] * area_scale,
                    ]));
                    // USD RectLight shines along -Z in local coords; emit outward
                    rt_scene.add_quad(c0, c3, c2, c1, emit_mat);
                    authored_area_lights += 1;
                }
                UsdLightKind::SphereLight { radius, .. } => {
                    let r = (f64::from(*radius).abs() * scene_scale).max(0.03) as f32;
                    let center = scale_map_up(xform_point(&light.world_transform_f64, [0.0, 0.0, 0.0]), up_axis_z, scene_scale);
                    let emit_mat = rt_scene.add_material(GpuRtMaterial::emissive(rad_clamped));
                    rt_scene.add_uv_sphere(center, r, 6, 8, emit_mat);
                    authored_area_lights += 1;
                }
                UsdLightKind::DistantLight { angle_deg } => {
                    let dir = map_up(
                        xform_dir(&mat3_from_4x4(&light.world_transform_f64), [0.0, 0.0, 1.0]),
                        up_axis_z,
                    );
                    env.sun_enabled = true;
                    env.sun_dir = normalize_f32([dir[0] as f32, dir[1] as f32, dir[2] as f32]);
                    env.sun_half_angle_rad = (angle_deg.max(0.2) * 0.5).to_radians();
                    env.sun_radiance = rad_clamped;
                }
                UsdLightKind::DomeLight { .. } => {
                    let dome = EnvironmentMap::from_usd_dome_light(light, (64, 32));
                    let summary = dome.to_rt_environment();
                    env.enabled = true;
                    env.zenith = summary.zenith;
                    env.horizon = summary.horizon;
                    hdri_dome = Some(dome);
                }
            }
        }

        // If the USD stage authored zero lights (e.g. Pixar Kitchen_set.usd layout stage),
        // install physically calibrated interior + window daylight lighting.
        if authored_area_lights == 0 && !env.enabled && !env.sun_enabled {
            let cx = 0.5 * (bmin[0] + bmax[0]);
            let cz = 0.5 * (bmin[2] + bmax[2]);
            let ceiling_y = if !ceiling_light_centers.is_empty() {
                let mut sum_x = 0.0_f32;
                let mut sum_y = 0.0_f32;
                let mut sum_z = 0.0_f32;
                for p in &ceiling_light_centers {
                    sum_x += p[0];
                    sum_y += p[1];
                    sum_z += p[2];
                }
                let inv = 1.0 / (ceiling_light_centers.len() as f32);
                let lx = sum_x * inv;
                let ly = sum_y * inv - 0.14;
                let lz = sum_z * inv;
                let emit_ceiling = rt_scene.add_material(GpuRtMaterial::emissive([22.0, 19.5, 16.0]));
                rt_scene.add_quad(
                    [lx - 0.55, ly, lz - 0.55],
                    [lx + 0.55, ly, lz - 0.55],
                    [lx + 0.55, ly, lz + 0.55],
                    [lx - 0.55, ly, lz + 0.55],
                    emit_ceiling,
                );
                ly
            } else {
                let ly = bmin[1] + 0.85 * (bmax[1] - bmin[1]);
                let emit_ceiling = rt_scene.add_material(GpuRtMaterial::emissive([20.0, 18.0, 15.5]));
                rt_scene.add_quad(
                    [cx - 0.6, ly, cz - 0.6],
                    [cx + 0.6, ly, cz - 0.6],
                    [cx + 0.6, ly, cz + 0.6],
                    [cx - 0.6, ly, cz + 0.6],
                    emit_ceiling,
                );
                ly
            };
            // Soft cool-white fill panel across the upper-front kitchen area for crisp bounce readability
            let fill_y = (ceiling_y - 0.25).max(bmin[1] + 1.2);
            let fill_mat = rt_scene.add_material(GpuRtMaterial::emissive([7.5, 8.2, 9.5]));
            rt_scene.add_quad(
                [cx - 1.4, fill_y, cz + 1.65],
                [cx + 1.4, fill_y, cz + 1.65],
                [cx + 1.4, fill_y - 0.45, cz + 1.15],
                [cx - 1.4, fill_y - 0.45, cz + 1.15],
                fill_mat,
            );
            env.enabled = true;
            env.zenith = [0.65, 0.82, 1.05];
            env.horizon = [0.95, 0.90, 0.82];
            env.sun_enabled = true;
            env.sun_dir = normalize_f32([0.45, 0.72, 0.52]);
            env.sun_half_angle_rad = 2.0_f32.to_radians();
            env.sun_radiance = [10.0, 9.2, 8.0];
            hdri_dome = Some(EnvironmentMap::from_procedural_sky(
                64,
                32,
                Vec3::new(0.65, 0.82, 1.05),
                Vec3::new(0.95, 0.90, 0.82),
                Vec3::new(0.45, 0.72, 0.52),
                Vec3::new(10.0, 9.2, 8.0),
                2.0_f64.to_radians(),
            ));
        }

        let _ = default_mat_id;
        rt_scene.build_bvh().map_err(|e| format!("BVH build failed: {e}"))?;

        let camera = if let Some(cam_spec) = usd.primary_camera() {
            ThinLensCamera::from_usd_camera(cam_spec, up_axis_z, scene_scale)
        } else {
            auto_frame_camera(&rt_scene, bmin, bmax, !ceiling_light_centers.is_empty())
        };

        let active_light_count = rt_scene.lights.len() + usize::from(env.enabled) + usize::from(env.sun_enabled);
        Ok(Self {
            triangle_count: rt_scene.triangles.len(),
            rt_scene,
            camera,
            env,
            hdri_dome,
            bounds_min: bmin,
            bounds_max: bmax,
            authored_camera_count: usd.cameras.len(),
            authored_light_count: usd.lights.len(),
            active_light_count,
            up_axis: up_axis_str,
            scene_scale,
        })
    }

    /// Converts one settled/rest panel of a `BSCHAR01` [`CharacterBundle`] into an [`RtScene`] + physical camera.
    pub fn from_character_bundle(
        bundle: &CharacterBundle,
        panel_index: u32,
        include_hair: bool,
    ) -> Result<Self, String> {
        bundle
            .validate()
            .map_err(|e| format!("invalid character bundle: {e}"))?;
        let panel = bundle
            .turnaround
            .panels
            .iter()
            .find(|p| p.panel_index == panel_index)
            .or_else(|| bundle.turnaround.panels.first())
            .ok_or_else(|| "character bundle contains zero panels".to_string())?;
        let snapshot = if bundle.settled_panels.is_empty() {
            None
        } else {
            bundle
                .settled_panels
                .iter()
                .find(|s| s.panel_index == panel.panel_index)
        };

        let mut rt_scene = RtScene::new();

        // Precompute average linear RGB per texture for fast flat-shader approximation on GPU RtScene
        let mut tex_avg: HashMap<&str, [f32; 3]> = HashMap::with_capacity(bundle.textures.len());
        for tex in &bundle.textures {
            tex_avg.insert(tex.id.as_str(), average_texture_linear_rgb(tex));
        }

        let mut mat_ids = Vec::with_capacity(bundle.materials.len());
        for spec in &bundle.materials {
            mat_ids.push(convert_character_material(spec, &tex_avg));
        }
        let gpu_mats = mat_ids
            .iter()
            .map(|&m| rt_scene.add_material(m))
            .collect::<Vec<_>>();

        let mut bmin = [f32::INFINITY; 3];
        let mut bmax = [f32::NEG_INFINITY; 3];

        for (si, sub) in bundle.submeshes.iter().enumerate() {
            if bundle
                .materials
                .get(sub.material_id as usize)
                .is_some_and(|m| m.kind == MaterialKind::Eyelash)
            {
                // Skip alpha-cutout eyelash cards in flat-shader RtScene to avoid opaque eyelid bars.
                continue;
            }
            let (positions, normals) = match snapshot {
                Some(snap) => (
                    snap.submesh_positions[si].as_slice(),
                    snap.submesh_normals[si].as_slice(),
                ),
                None => (sub.positions.as_slice(), sub.normals.as_slice()),
            };
            let mat_id = gpu_mats
                .get(sub.material_id as usize)
                .copied()
                .unwrap_or(0);
            for &[ia, ib, ic] in &sub.indices {
                let (i0, i1, i2) = (ia as usize, ib as usize, ic as usize);
                if i0 >= positions.len() || i1 >= positions.len() || i2 >= positions.len() {
                    continue;
                }
                let p0 = positions[i0];
                let p1 = positions[i1];
                let p2 = positions[i2];
                let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
                let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
                let area_v = cross_f32(e1, e2);
                if dot_f32(area_v, area_v) <= 1e-16 {
                    continue;
                }
                let fn_ = normalize_f32(area_v);
                let n0 = normalize_or(normals[i0], fn_);
                let n1 = normalize_or(normals[i1], fn_);
                let n2 = normalize_or(normals[i2], fn_);
                rt_scene.add_triangle_with_normals(p0, p1, p2, n0, n1, n2, mat_id);
                for p in [p0, p1, p2] {
                    for c in 0..3 {
                        bmin[c] = bmin[c].min(p[c]);
                        bmax[c] = bmax[c].max(p[c]);
                    }
                }
            }
        }

        // Convert settled hair strands into ribbon triangles so hair silhouette + shading render on GPU
        let eye_pos = [
            panel.camera.eye[0] as f32,
            panel.camera.eye[1] as f32,
            panel.camera.eye[2] as f32,
        ];
        if include_hair {
            let mut hair_mat_cache: HashMap<(u32, u16, u16), u32> = HashMap::new();
            for (s_idx, strand) in bundle.hair.strands.iter().enumerate() {
                let pts = match snapshot {
                    Some(snap) => snap.strand_points[s_idx].as_slice(),
                    None => strand.points.as_slice(),
                };
                if pts.len() < 2 {
                    continue;
                }
                let key = (
                    strand.material_id,
                    (strand.melanin.clamp(0.0, 2.0) * 100.0).round() as u16,
                    (strand.roughness.clamp(0.04, 1.0) * 100.0).round() as u16,
                );
                let hmat_id = *hair_mat_cache.entry(key).or_insert_with(|| {
                    let sigma_a = sigma_a_from_melanin(
                        f64::from(strand.melanin),
                        f64::from(strand.pheomelanin),
                    );
                    let col = [
                        ((-0.55 * sigma_a.x).exp() * 0.65).clamp(0.03, 0.92) as f32,
                        ((-0.55 * sigma_a.y).exp() * 0.60).clamp(0.02, 0.90) as f32,
                        ((-0.55 * sigma_a.z).exp() * 0.55).clamp(0.02, 0.88) as f32,
                    ];
                    let gm = GpuRtMaterial::metallic_roughness(
                        col,
                        0.05,
                        strand.roughness.clamp(0.18, 0.85),
                    );
                    rt_scene.add_material(gm)
                });

                for k in 0..(pts.len() - 1) {
                    let p0 = pts[k];
                    let p1 = pts[k + 1];
                    let r0 = strand.radii[k].clamp(0.0005, 0.02);
                    let r1 = strand.radii[k + 1].clamp(0.0005, 0.02);
                    let seg = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
                    if dot_f32(seg, seg) <= 1e-12 {
                        continue;
                    }
                    let mid = [
                        0.5 * (p0[0] + p1[0]),
                        0.5 * (p0[1] + p1[1]),
                        0.5 * (p0[2] + p1[2]),
                    ];
                    let to_cam = [eye_pos[0] - mid[0], eye_pos[1] - mid[1], eye_pos[2] - mid[2]];
                    let side = normalize_f32(cross_f32(seg, to_cam));
                    let front_n = normalize_f32(cross_f32(side, seg));
                    let a = [p0[0] - side[0] * r0, p0[1] - side[1] * r0, p0[2] - side[2] * r0];
                    let b = [p0[0] + side[0] * r0, p0[1] + side[1] * r0, p0[2] + side[2] * r0];
                    let c = [p1[0] + side[0] * r1, p1[1] + side[1] * r1, p1[2] + side[2] * r1];
                    let d = [p1[0] - side[0] * r1, p1[1] - side[1] * r1, p1[2] - side[2] * r1];
                    rt_scene.add_triangle_with_normals(a, b, c, front_n, front_n, front_n, hmat_id);
                    rt_scene.add_triangle_with_normals(a, c, d, front_n, front_n, front_n, hmat_id);
                }
            }
        }

        // Add subtle studio cyclorama floor plane under character feet so background reads cleanly
        if bmin[1].is_finite() {
            let floor_mat = rt_scene.add_material(GpuRtMaterial::metallic_roughness(
                [0.48, 0.47, 0.46],
                0.0,
                0.78,
            ));
            let fy = bmin[1] - 0.002;
            let cx = 0.5 * (bmin[0] + bmax[0]);
            let cz = 0.5 * (bmin[2] + bmax[2]);
            rt_scene.add_quad(
                [cx - 80.0, fy, cz + 80.0],
                [cx + 80.0, fy, cz + 80.0],
                [cx + 80.0, fy, cz - 80.0],
                [cx - 80.0, fy, cz - 80.0],
                floor_mat,
            );
        }

        // Convert studio area lights (softboxes) into emissive quads in RtScene,
        // keeping quads outside the camera's forward view frustum so they illuminate cleanly
        // without blocking primary camera rays (matching StudioScene lights_visible_to_camera = false).
        let cam_eye = [
            panel.camera.eye[0] as f32,
            panel.camera.eye[1] as f32,
            panel.camera.eye[2] as f32,
        ];
        let cam_target = [
            panel.camera.target[0] as f32,
            panel.camera.target[1] as f32,
            panel.camera.target[2] as f32,
        ];
        let cam_fwd = normalize_f32([
            cam_target[0] - cam_eye[0],
            cam_target[1] - cam_eye[1],
            cam_target[2] - cam_eye[2],
        ]);
        let ls = panel.light_scale;
        for al in &bundle.turnaround.lighting.area_lights {
            let emit = [
                al.color_linear[0].max(0.0) * al.intensity.max(0.0) * ls[0].max(0.0),
                al.color_linear[1].max(0.0) * al.intensity.max(0.0) * ls[1].max(0.0),
                al.color_linear[2].max(0.0) * al.intensity.max(0.0) * ls[2].max(0.0),
            ];
            let lmat = rt_scene.add_material(GpuRtMaterial::emissive(emit));
            let u = normalize_f32(al.u_axis);
            let v = normalize_f32(al.v_axis);
            let hu = al.half_extents[0].abs();
            let hv = al.half_extents[1].abs();
            let mut c = al.center;
            let rel_cam = [c[0] - cam_eye[0], c[1] - cam_eye[1], c[2] - cam_eye[2]];
            let fwd_dist = dot_f32(rel_cam, cam_fwd);
            if fwd_dist > -0.35 {
                // Shift light behind the camera plane along -cam_fwd so it never occludes primary rays
                let shift = fwd_dist + 0.65;
                c[0] -= cam_fwd[0] * shift;
                c[1] -= cam_fwd[1] * shift;
                c[2] -= cam_fwd[2] * shift;
            }
            let p0 = [
                c[0] - u[0] * hu - v[0] * hv,
                c[1] - u[1] * hu - v[1] * hv,
                c[2] - u[2] * hu - v[2] * hv,
            ];
            let p1 = [
                c[0] + u[0] * hu - v[0] * hv,
                c[1] + u[1] * hu - v[1] * hv,
                c[2] + u[2] * hu - v[2] * hv,
            ];
            let p2 = [
                c[0] + u[0] * hu + v[0] * hv,
                c[1] + u[1] * hu + v[1] * hv,
                c[2] + u[2] * hu + v[2] * hv,
            ];
            let p3 = [
                c[0] - u[0] * hu + v[0] * hv,
                c[1] - u[1] * hu + v[1] * hv,
                c[2] - u[2] * hu + v[2] * hv,
            ];
            rt_scene.add_quad(p0, p1, p2, p3, lmat);
        }

        rt_scene.build_bvh().map_err(|e| format!("BVH build failed: {e}"))?;

        let aspect = 16.0 / 9.0;
        let pinhole = crate::scene::Camera {
            eye: Vec3::new(panel.camera.eye[0], panel.camera.eye[1], panel.camera.eye[2]),
            look_at: Vec3::new(
                panel.camera.target[0],
                panel.camera.target[1],
                panel.camera.target[2],
            ),
            up: Vec3::new(panel.camera.up[0], panel.camera.up[1], panel.camera.up[2]),
            fov_y_deg: panel.camera.fov_y_deg,
        };
        let camera = ThinLensCamera::from_pinhole(&pinhole, 36.0, aspect, 0.0, None);

        let dec = |c: [u8; 3]| -> [f32; 3] {
            [
                srgb_to_linear_f64(f64::from(c[0]) / 255.0) as f32,
                srgb_to_linear_f64(f64::from(c[1]) / 255.0) as f32,
                srgb_to_linear_f64(f64::from(c[2]) / 255.0) as f32,
            ]
        };
        let env = RtEnvironment {
            enabled: true,
            zenith: dec(bundle.turnaround.lighting.backdrop_top_srgb),
            horizon: dec(bundle.turnaround.lighting.backdrop_mid_srgb),
            sun_enabled: false,
            ..RtEnvironment::default()
        };

        let active_light_count = rt_scene.lights.len() + 1;
        Ok(Self {
            triangle_count: rt_scene.triangles.len(),
            rt_scene,
            camera,
            env,
            hdri_dome: None,
            bounds_min: bmin,
            bounds_max: bmax,
            authored_camera_count: bundle.turnaround.panels.len(),
            authored_light_count: bundle.turnaround.lighting.area_lights.len(),
            active_light_count,
            up_axis: "Y".to_owned(),
            scene_scale: 1.0,
        })
    }

    /// Executes the unified GPU or CPU path tracer with the selected color pipeline.
    pub fn render(&mut self, params: &RtJobParams) -> Result<RtJobOutput, String> {
        let aspect = f64::from(params.width.max(1)) / f64::from(params.height.max(1));
        let rt_cam: RtCamera = self.camera.to_rt_camera(aspect);

        let aces_ctx = match params.color_pipeline {
            ColorPipeline::OcioAces2 => Some(Aces2ColorContext::new(65)?),
            ColorPipeline::Khronos => None,
        };
        let khronos_lut = match (params.backend, params.color_pipeline) {
            (RenderBackend::Gpu, ColorPipeline::Khronos) => Some(bake_khronos_gpu_lut3d(65)?),
            _ => None,
        };

        match params.backend {
            RenderBackend::Gpu => {
                let mut pt = GpuPathTracer::new()
                    .map_err(|e| format!("failed to initialize GpuPathTracer: {e}"))?;
                let adapter_name = format!("{} ({})", pt.adapter_name(), pt.backend());
                pt.upload_scene(&mut self.rt_scene)
                    .map_err(|e| format!("GPU upload_scene failed: {e}"))?;

                let tone_map = if let Some(ref ctx) = aces_ctx {
                    pt.set_lut3d(Some(&ctx.gpu_lut))
                        .map_err(|e| format!("GPU set_lut3d failed: {e}"))?;
                    RtToneMapMode::Lut3D
                } else if let Some(ref klut) = khronos_lut {
                    pt.set_lut3d(Some(klut))
                        .map_err(|e| format!("GPU set_lut3d failed: {e}"))?;
                    RtToneMapMode::Lut3D
                } else {
                    RtToneMapMode::AcesFilmic
                };

                let rt_params = RtRenderParams {
                    width: params.width,
                    height: params.height,
                    samples_per_dispatch: params.spp,
                    sample_offset: 0,
                    max_bounces: params.max_bounces,
                    base_seed: params.seed,
                    reset_accum: true,
                    exposure_scale: params.exposure_scale,
                    tone_map,
                    readback_hdr: true,
                };
                let out = pt
                    .render(&rt_cam, &self.env, &rt_params)
                    .map_err(|e| format!("GPU render failed: {e}"))?;
                let hdr = out.hdr_rgba32f.unwrap_or_default();
                let output_sha256 = sha256_hex(&out.display_rgba8);

                Ok(RtJobOutput {
                    width: out.width,
                    height: out.height,
                    spp: out.total_samples,
                    backend: RenderBackend::Gpu,
                    adapter_name,
                    color_pipeline: params.color_pipeline,
                    triangle_count: self.triangle_count,
                    total_rays: out.total_rays,
                    wall_ms: out.wall_ms,
                    mrays_per_sec: out.mrays_per_sec,
                    peak_rss_mib: peak_rss_mib(),
                    output_sha256,
                    camera_count: self.authored_camera_count.max(1),
                    light_count: self.active_light_count,
                    display_rgba8: out.display_rgba8,
                    hdr_rgba32f: hdr,
                })
            }
            RenderBackend::Cpu => {
                let rt_params = RtRenderParams {
                    width: params.width,
                    height: params.height,
                    samples_per_dispatch: params.spp,
                    sample_offset: 0,
                    max_bounces: params.max_bounces,
                    base_seed: params.seed,
                    reset_accum: true,
                    exposure_scale: params.exposure_scale,
                    tone_map: RtToneMapMode::RawSrgb,
                    readback_hdr: true,
                };
                let out = cpu_trace_scene(&mut self.rt_scene, &rt_cam, &self.env, None, &rt_params)
                    .map_err(|e| format!("CPU render failed: {e}"))?;
                let hdr = out.hdr_rgba32f.unwrap_or_default();

                let t_color = std::time::Instant::now();
                let display_rgba8 = match params.color_pipeline {
                    ColorPipeline::OcioAces2 => {
                        let ctx = aces_ctx.as_ref().expect("aces_ctx initialized");
                        ctx.transform_hdr_to_rgba8_parallel(
                            params.width,
                            params.height,
                            &hdr,
                            1.0,
                        )?
                    }
                    ColorPipeline::Khronos => apply_khronos_hdr_to_rgba8_parallel(
                        params.width,
                        params.height,
                        &hdr,
                        1.0,
                    ),
                };
                let color_ms = t_color.elapsed().as_secs_f64() * 1e3;
                let wall_ms = out.wall_ms + color_ms;
                let mrays_per_sec = (out.total_rays as f64 / 1e6) / (wall_ms * 1e-3).max(1e-9);
                let output_sha256 = sha256_hex(&display_rgba8);

                Ok(RtJobOutput {
                    width: out.width,
                    height: out.height,
                    spp: out.total_samples,
                    backend: RenderBackend::Cpu,
                    adapter_name: "cpu_trace_scene + OCIO2.6 parallel".to_owned(),
                    color_pipeline: params.color_pipeline,
                    triangle_count: self.triangle_count,
                    total_rays: out.total_rays,
                    wall_ms,
                    mrays_per_sec,
                    peak_rss_mib: peak_rss_mib(),
                    output_sha256,
                    camera_count: self.authored_camera_count.max(1),
                    light_count: self.active_light_count,
                    display_rgba8,
                    hdr_rgba32f: hdr,
                })
            }
        }
    }
}

fn auto_frame_camera(
    _rt_scene: &RtScene,
    bmin: [f32; 3],
    bmax: [f32; 3],
    has_ceiling_light: bool,
) -> ThinLensCamera {
    let ext = [bmax[0] - bmin[0], bmax[1] - bmin[1], bmax[2] - bmin[2]];
    let center = Vec3::new(
        f64::from(bmin[0] + bmax[0]) * 0.5,
        f64::from(bmin[1] + bmax[1]) * 0.5,
        f64::from(bmin[2] + bmax[2]) * 0.5,
    );
    if has_ceiling_light {
        // Interior architectural stage (e.g. Pixar Kitchen_set.usd): place physical camera
        // inside the room on the south-west side looking across the counter/island toward the north wall.
        let eye = Vec3::new(
            f64::from(bmin[0]) + f64::from(ext[0]) * 0.24,
            f64::from(bmin[1]) + f64::from(ext[1]) * 0.44,
            f64::from(bmin[2]) + f64::from(ext[2]) * 0.78,
        );
        let look_at = Vec3::new(
            f64::from(bmin[0]) + f64::from(ext[0]) * 0.62,
            f64::from(bmin[1]) + f64::from(ext[1]) * 0.36,
            f64::from(bmin[2]) + f64::from(ext[2]) * 0.34,
        );
        let focus_dist = (look_at - eye).length().max(0.5);
        ThinLensCamera::new(
            eye,
            look_at,
            Vec3::new(0.0, 1.0, 0.0),
            28.0,
            36.0,
            0.0,
            focus_dist,
        )
    } else {
        let radius = 0.5 * (f64::from(ext[0]).powi(2) + f64::from(ext[1]).powi(2) + f64::from(ext[2]).powi(2)).sqrt().max(0.5);
        let eye = center + Vec3::new(radius * 0.85, radius * 0.55, radius * 1.45);
        let focus_dist = (center - eye).length().max(0.5);
        ThinLensCamera::new(
            eye,
            center,
            Vec3::new(0.0, 1.0, 0.0),
            40.0,
            36.0,
            0.0,
            focus_dist,
        )
    }
}

fn convert_usd_material(spec: &UsdMaterialSpec) -> GpuRtMaterial {
    if let Some(ref ps) = spec.preview_surface {
        let base_color = ps
            .diffuse_color
            .value()
            .copied()
            .unwrap_or_else(|| infer_albedo_from_name(&spec.path));
        let emissive = ps.emissive_color.value().copied().unwrap_or([0.0; 3]);
        if emissive[0].max(emissive[1]).max(emissive[2]) > 1e-4 {
            return GpuRtMaterial::emissive(emissive);
        }
        let opacity = ps.opacity.value().copied().unwrap_or(1.0);
        let ior = ps.ior.value().copied().unwrap_or(1.5).clamp(1.01, 2.5);
        if opacity < 0.5 {
            return GpuRtMaterial::dielectric(base_color, ior);
        }
        let metallic = ps.metallic.value().copied().unwrap_or(0.0).clamp(0.0, 1.0);
        let roughness = ps.roughness.value().copied().unwrap_or(0.45).clamp(0.04, 1.0);
        return GpuRtMaterial::metallic_roughness(base_color, metallic, roughness);
    }
    infer_material_from_prim_path(&spec.path)
}

fn infer_albedo_from_name(path: &str) -> [f32; 3] {
    let lower = path.to_ascii_lowercase();
    if lower.contains("red") || lower.contains("cherry") || lower.contains("apple") {
        [0.62, 0.16, 0.14]
    } else if lower.contains("green") || lower.contains("leaf") || lower.contains("herb") {
        [0.20, 0.45, 0.18]
    } else if lower.contains("blue") {
        [0.18, 0.34, 0.62]
    } else if lower.contains("yellow") || lower.contains("cheerio") || lower.contains("butter") {
        [0.78, 0.62, 0.24]
    } else if lower.contains("wood") || lower.contains("chair") || lower.contains("table") || lower.contains("cabinet") || lower.contains("floor") || lower.contains("board") {
        [0.44, 0.29, 0.18]
    } else if lower.contains("dark") || lower.contains("iron") || lower.contains("cast") || lower.contains("stove") {
        [0.18, 0.18, 0.20]
    } else {
        [0.68, 0.66, 0.62]
    }
}

fn infer_material_from_prim_path(path: &str) -> GpuRtMaterial {
    let lower = path.to_ascii_lowercase();
    if lower.contains("ceilinglight") && (lower.contains("bulb") || lower.contains("lens") || lower.contains("globe")) {
        return GpuRtMaterial::emissive([12.0, 10.8, 9.0]);
    }
    if lower.contains("copper") || lower.contains("brass") {
        return GpuRtMaterial::metallic_roughness([0.85, 0.56, 0.34], 0.95, 0.22);
    }
    if lower.contains("chrome")
        || lower.contains("steel")
        || lower.contains("faucet")
        || lower.contains("sink")
        || lower.contains("spoon")
        || lower.contains("fork")
        || lower.contains("knife")
        || lower.contains("kettle")
        || lower.contains("pot")
        || lower.contains("pan")
        || lower.contains("nail")
        || lower.contains("handle")
        || lower.contains("knob")
        || lower.contains("toaster")
    {
        let tint = if lower.contains("dark") {
            [0.32, 0.32, 0.34]
        } else {
            [0.78, 0.79, 0.81]
        };
        return GpuRtMaterial::metallic_roughness(tint, 0.85, 0.26);
    }
    if lower.contains("glass") || lower.contains("bottle") || lower.contains("jar") {
        return GpuRtMaterial::dielectric([0.92, 0.96, 0.98], 1.5);
    }
    if lower.contains("ceramic") || lower.contains("bowl") || lower.contains("plate") || lower.contains("cup") || lower.contains("mug") || lower.contains("refrigerator") || lower.contains("fridge") {
        let base = if lower.contains("dark") {
            [0.24, 0.26, 0.30]
        } else {
            [0.82, 0.81, 0.79]
        };
        return GpuRtMaterial::metallic_roughness(base, 0.0, 0.22);
    }
    if lower.contains("wood")
        || lower.contains("cabinet")
        || lower.contains("chair")
        || lower.contains("table")
        || lower.contains("shelf")
        || lower.contains("drawer")
        || lower.contains("door")
        || lower.contains("floor")
        || lower.contains("cutting")
        || lower.contains("hanger")
    {
        let base = if lower.contains("dark") {
            [0.26, 0.17, 0.11]
        } else {
            [0.48, 0.33, 0.21]
        };
        return GpuRtMaterial::metallic_roughness(base, 0.0, 0.48);
    }
    if lower.contains("tile") || lower.contains("counter") || lower.contains("wall") || lower.contains("ceiling") {
        return GpuRtMaterial::metallic_roughness([0.74, 0.72, 0.68], 0.0, 0.58);
    }
    // Subtle deterministic albedo tint per prim path so distinct props read cleanly
    let h = sha256_hex(path.as_bytes());
    let b0 = u8::from_str_radix(&h[0..2], 16).unwrap_or(160);
    let b1 = u8::from_str_radix(&h[2..4], 16).unwrap_or(160);
    let b2 = u8::from_str_radix(&h[4..6], 16).unwrap_or(160);
    let tone = infer_albedo_from_name(path);
    let tint = [
        (tone[0] * (0.85 + 0.30 * (f32::from(b0) / 255.0))).clamp(0.08, 0.92),
        (tone[1] * (0.85 + 0.30 * (f32::from(b1) / 255.0))).clamp(0.08, 0.92),
        (tone[2] * (0.85 + 0.30 * (f32::from(b2) / 255.0))).clamp(0.08, 0.92),
    ];
    GpuRtMaterial::metallic_roughness(tint, 0.0, 0.52)
}

fn convert_character_material(
    spec: &MaterialSpec,
    tex_avg: &HashMap<&str, [f32; 3]>,
) -> GpuRtMaterial {
    let mut base = [
        spec.base_color_linear[0].clamp(0.0, 1.0),
        spec.base_color_linear[1].clamp(0.0, 1.0),
        spec.base_color_linear[2].clamp(0.0, 1.0),
    ];
    if let Some(ref tid) = spec.albedo_tex
        && let Some(&avg) = tex_avg.get(tid.as_str())
    {
        base = [base[0] * avg[0], base[1] * avg[1], base[2] * avg[2]];
    }
    let rough = spec.roughness.clamp(0.04, 1.0);
    let met = spec.metallic.clamp(0.0, 1.0);
    match spec.kind {
        MaterialKind::EyeCornea => GpuRtMaterial::dielectric(
            if base[0].max(base[1]).max(base[2]) < 0.02 {
                [0.98, 0.99, 1.0]
            } else {
                base
            },
            spec.ior.max(1.30),
        ),
        MaterialKind::SkinSss | MaterialKind::Lip => {
            GpuRtMaterial::metallic_roughness(base, 0.0, rough.clamp(0.28, 0.65))
        }
        MaterialKind::Hair => GpuRtMaterial::metallic_roughness(
            if base[0].max(base[1]).max(base[2]) < 0.01 {
                [0.22, 0.14, 0.09]
            } else {
                base
            },
            0.05,
            rough,
        ),
        MaterialKind::Cloth | MaterialKind::EyeIris | MaterialKind::Eyelash => {
            GpuRtMaterial::metallic_roughness(base, met, rough)
        }
    }
}

fn average_texture_linear_rgb(tex: &scene::character::TextureAsset) -> [f32; 3] {
    let ch = tex.channels as usize;
    if ch == 0 || tex.data.is_empty() {
        return [1.0, 1.0, 1.0];
    }
    let px_count = (tex.data.len() / ch).max(1);
    let step = (px_count / 4096).max(1);
    let mut sum = [0.0_f64; 3];
    let mut cnt = 0_usize;
    let mut i = 0_usize;
    while i < px_count {
        let off = i * ch;
        let dec = |v: u8| -> f64 {
            let n = f64::from(v) / 255.0;
            if tex.is_srgb {
                srgb_to_linear_f64(n)
            } else {
                n
            }
        };
        if ch == 1 {
            let g = dec(tex.data[off]);
            sum[0] += g;
            sum[1] += g;
            sum[2] += g;
        } else {
            sum[0] += dec(tex.data[off]);
            sum[1] += dec(tex.data[off + 1]);
            sum[2] += dec(tex.data[off + 2]);
        }
        cnt += 1;
        i += step;
    }
    let inv = 1.0 / (cnt.max(1) as f64);
    [
        (sum[0] * inv) as f32,
        (sum[1] * inv) as f32,
        (sum[2] * inv) as f32,
    ]
}

#[inline]
fn xform_point(m: &[[f64; 4]; 4], p: [f32; 3]) -> [f64; 3] {
    let x = f64::from(p[0]);
    let y = f64::from(p[1]);
    let z = f64::from(p[2]);
    [
        m[0][0] * x + m[0][1] * y + m[0][2] * z + m[0][3],
        m[1][0] * x + m[1][1] * y + m[1][2] * z + m[1][3],
        m[2][0] * x + m[2][1] * y + m[2][2] * z + m[2][3],
    ]
}

#[inline]
fn map_up(p: [f64; 3], up_axis_z: bool) -> [f64; 3] {
    if up_axis_z {
        [p[0], p[2], -p[1]]
    } else {
        p
    }
}

#[inline]
fn scale_map_up(p: [f64; 3], up_axis_z: bool, scale: f64) -> [f32; 3] {
    let m = map_up(p, up_axis_z);
    [(m[0] * scale) as f32, (m[1] * scale) as f32, (m[2] * scale) as f32]
}

#[inline]
fn mat3_from_4x4(m: &[[f64; 4]; 4]) -> [[f64; 3]; 3] {
    [
        [m[0][0], m[0][1], m[0][2]],
        [m[1][0], m[1][1], m[1][2]],
        [m[2][0], m[2][1], m[2][2]],
    ]
}

#[inline]
fn mat3_det(m: &[[f64; 4]; 4]) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

#[inline]
fn mat3_cofactor_transpose(m: &[[f64; 4]; 4]) -> [[f64; 3]; 3] {
    [
        [
            m[1][1] * m[2][2] - m[1][2] * m[2][1],
            m[1][2] * m[2][0] - m[1][0] * m[2][2],
            m[1][0] * m[2][1] - m[1][1] * m[2][0],
        ],
        [
            m[0][2] * m[2][1] - m[0][1] * m[2][2],
            m[0][0] * m[2][2] - m[0][2] * m[2][0],
            m[0][1] * m[2][0] - m[0][0] * m[2][1],
        ],
        [
            m[0][1] * m[1][2] - m[0][2] * m[1][1],
            m[0][2] * m[1][0] - m[0][0] * m[1][2],
            m[0][0] * m[1][1] - m[0][1] * m[1][0],
        ],
    ]
}

#[inline]
fn xform_dir(m: &[[f64; 3]; 3], d: [f32; 3]) -> [f64; 3] {
    let x = f64::from(d[0]);
    let y = f64::from(d[1]);
    let z = f64::from(d[2]);
    [
        m[0][0] * x + m[0][1] * y + m[0][2] * z,
        m[1][0] * x + m[1][1] * y + m[1][2] * z,
        m[2][0] * x + m[2][1] * y + m[2][2] * z,
    ]
}

#[inline]
fn all_finite3(v: [f32; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

#[inline]
fn dot_f32(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross_f32(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn normalize_f32(a: [f32; 3]) -> [f32; 3] {
    let len = dot_f32(a, a).sqrt();
    if len.is_finite() && len > 1e-12 {
        let inv = 1.0 / len;
        [a[0] * inv, a[1] * inv, a[2] * inv]
    } else {
        [0.0, 1.0, 0.0]
    }
}

#[inline]
fn normalize_or(a: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let len = dot_f32(a, a).sqrt();
    if len.is_finite() && len > 1e-8 {
        let inv = 1.0 / len;
        [a[0] * inv, a[1] * inv, a[2] * inv]
    } else {
        fallback
    }
}
