// Standalone Display Tonemap Pass for ComputeBvh (`GpuPathTracer`).
// Split into its own WGSL module so ComputeBvh path-tracing keeps minimal register
// pressure on FXC and DXC compiles tonemap_main independently in milliseconds.

const LUT_MODE_OFF: u32 = 0u;
const LUT_MODE_LINEAR: u32 = 1u;

const TONE_RAW_SRGB: u32 = 0u;
const TONE_ACES_FILMIC: u32 = 1u;
const TONE_LUT3D: u32 = 2u;

struct RtUniforms {
    cam_origin: vec4<f32>,
    cam_forward: vec4<f32>,
    cam_right: vec4<f32>,
    cam_up: vec4<f32>,
    env_zenith: vec4<f32>,
    env_horizon: vec4<f32>,
    env_sun_dir: vec4<f32>,
    env_sun_radiance: vec4<f32>,
    wb_params: vec4<f32>,
    hdri_fparams: vec4<f32>,
    img_params: vec4<u32>,
    rng_params: vec4<u32>,
    scene_counts: vec4<u32>,
    lut_params: vec4<u32>,
    lut_shaper: vec4<f32>,
    lut_domain_min: vec4<f32>,
    lut_domain_max: vec4<f32>,
    atlas_offsets: vec4<u32>,
    hdri_params: vec4<u32>,
    hdri_params2: vec4<u32>,
};

@group(0) @binding(0) var<uniform> params: RtUniforms;
@group(0) @binding(5) var<storage, read> atlas_tables: array<vec4<f32>>;
@group(0) @binding(6) var<storage, read_write> accum_buffers: array<vec4<f32>>;
@group(0) @binding(7) var<storage, read_write> out_rgba8: array<u32>;

fn linear_to_srgb_ch(c: f32) -> f32 {
    let x = clamp(c, 0.0, 1.0);
    if (x <= 0.0031308) {
        return x * 12.92;
    }
    return 1.055 * pow(max(x, 1e-6), 1.0 / 2.4) - 0.055;
}

fn linear_to_srgb(rgb: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        linear_to_srgb_ch(rgb.x),
        linear_to_srgb_ch(rgb.y),
        linear_to_srgb_ch(rgb.z),
    );
}

fn aces_filmic_narkowicz(x: vec3<f32>) -> vec3<f32> {
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    return clamp((x * (a * x + b)) / (x * (c * x + d) + e), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn lut3d_normalize(rgb: vec3<f32>) -> vec3<f32> {
    let mode = params.lut_params.y;
    if (mode == LUT_MODE_LINEAR) {
        let span = max(params.lut_domain_max.xyz - params.lut_domain_min.xyz, vec3<f32>(1e-6));
        return clamp((rgb - params.lut_domain_min.xyz) / span, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    let eps = max(params.lut_shaper.x, 1e-6);
    let max_lin = max(params.lut_shaper.y, 1e-3);
    let log_eps = log2(eps);
    let inv_span = 1.0 / max(log2(max_lin + eps) - log_eps, 1e-6);
    let v = max(rgb, vec3<f32>(0.0));
    return clamp((log2(v + vec3<f32>(eps)) - vec3<f32>(log_eps)) * inv_span, vec3<f32>(0.0), vec3<f32>(1.0));
}

fn sample_lut3d_trilinear(rgb: vec3<f32>) -> vec3<f32> {
    let n = params.lut_params.x;
    if (n < 2u) {
        return linear_to_srgb(rgb);
    }
    let u = lut3d_normalize(rgb);
    let scale = f32(n - 1u);
    let cx = u.x * scale;
    let cy = u.y * scale;
    let cz = u.z * scale;

    let max_idx = i32(n) - 2;
    let x0 = min(i32(floor(cx)), max_idx);
    let y0 = min(i32(floor(cy)), max_idx);
    let z0 = min(i32(floor(cz)), max_idx);
    let fx = cx - f32(x0);
    let fy = cy - f32(y0);
    let fz = cz - f32(z0);

    let ni = i32(n);
    let base = i32(params.atlas_offsets.w);
    let idx000 = base + (z0 * ni + y0) * ni + x0;
    let c000 = atlas_tables[idx000].xyz;
    let c100 = atlas_tables[idx000 + 1].xyz;
    let c010 = atlas_tables[idx000 + ni].xyz;
    let c110 = atlas_tables[idx000 + ni + 1].xyz;
    let dz = ni * ni;
    let c001 = atlas_tables[idx000 + dz].xyz;
    let c101 = atlas_tables[idx000 + dz + 1].xyz;
    let c011 = atlas_tables[idx000 + dz + ni].xyz;
    let c111 = atlas_tables[idx000 + dz + ni + 1].xyz;

    let c00 = mix(c000, c100, fx);
    let c10 = mix(c010, c110, fx);
    let c01 = mix(c001, c101, fx);
    let c11 = mix(c011, c111, fx);
    let c0 = mix(c00, c10, fy);
    let c1 = mix(c01, c11, fy);
    return mix(c0, c1, fz);
}

fn pack_rgba8(rgb: vec3<f32>) -> u32 {
    let r = u32(round(clamp(rgb.x, 0.0, 1.0) * 255.0));
    let g = u32(round(clamp(rgb.y, 0.0, 1.0) * 255.0));
    let b = u32(round(clamp(rgb.z, 0.0, 1.0) * 255.0));
    return r | (g << 8u) | (b << 16u) | (255u << 24u);
}

@compute @workgroup_size(8, 8, 1)
fn tonemap_main(
    @builtin(global_invocation_id) gid: vec3<u32>,
) {
    let width = params.img_params.x;
    let height = params.img_params.y;
    if (gid.x >= width || gid.y >= height) {
        return;
    }
    let px_idx = gid.y * width + gid.x;
    let acc = accum_buffers[px_idx];
    let mean_hdr = (acc.xyz / max(acc.w, 1.0)) * params.env_sun_radiance.w * params.wb_params.xyz;
    var display_rgb: vec3<f32>;
    let tone_mode = params.rng_params.w;
    if (tone_mode == TONE_LUT3D && params.lut_params.y != LUT_MODE_OFF) {
        let lut_rgb = sample_lut3d_trilinear(mean_hdr);
        if (params.lut_params.z != 0u) {
            display_rgb = lut_rgb;
        } else {
            display_rgb = linear_to_srgb(lut_rgb);
        }
    } else if (tone_mode == TONE_ACES_FILMIC) {
        display_rgb = linear_to_srgb(aces_filmic_narkowicz(mean_hdr));
    } else {
        display_rgb = linear_to_srgb(mean_hdr);
    }
    out_rgba8[px_idx] = pack_rgba8(display_rgb);
}
