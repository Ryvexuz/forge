const PI: f32 = 3.14159265358979323846;
const INV_PI: f32 = 0.31830988618379067154;
const INV_TAU: f32 = 0.15915494309189533577;
const MIN_ALPHA: f32 = 1.0e-4;

struct FrameUniform {
    view_proj: mat4x4<f32>,
    eye_pos: vec4<f32>,       // xyz = eye, w = exposure
    light_dir: vec4<f32>,     // xyz = normalize(to_light), w = image.intensity
    light_color: vec4<f32>,   // rgb = light.color, w = env_is_constant (1.0 or 0.0)
    hemi_up: vec4<f32>,       // xyz = normalize(hemi.up), w = env_mip_count
    hemi_sky: vec4<f32>,      // rgb = hemi.sky, w = env_width
    hemi_ground: vec4<f32>,   // rgb = hemi.ground, w = env_height
    env_const: vec4<f32>,     // rgb = constant env color, w = lut_size
    viewport: vec4<f32>,      // x = render_width, y = render_height, z = shadow_enabled, w = pcf_radius
    shadow_centre: vec4<f32>, // xyz = focus_center, w = inv_radius
    shadow_right: vec4<f32>,  // xyz = right, w = map_size
    shadow_up: vec4<f32>,     // xyz = up, w = texel_bias_scale (2 * focus_radius / map_size)
    shadow_fwd: vec4<f32>,    // xyz = forward, w = bias_const_texels + pcf_radius
    shadow_bias: vec4<f32>,   // x = bias_slope, y = max_slope, z = z_min, w = z_max
};

struct ObjectUniform {
    model: mat4x4<f32>,
    normal_mat: mat4x4<f32>,
    base_color: vec4<f32>,  // rgb = base_color, a = alpha
    pbr_factors: vec4<f32>, // x = metallic, y = roughness, z = alpha_cutoff (<0 if opaque), w = unused
    emissive: vec4<f32>,    // rgb = emissive
};

@group(0) @binding(0) var<uniform> frame: FrameUniform;
@group(0) @binding(1) var env_tex: texture_2d<f32>;
@group(0) @binding(2) var lut_tex: texture_2d<f32>;
@group(0) @binding(3) var shadow_tex: texture_depth_2d;

@group(1) @binding(0) var<uniform> obj: ObjectUniform;
@group(1) @binding(1) var base_color_tex: texture_2d<f32>;
@group(1) @binding(2) var base_color_samp: sampler;
@group(1) @binding(3) var mr_tex: texture_2d<f32>;
@group(1) @binding(4) var mr_samp: sampler;

struct VertexIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
};

struct VertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) clip_zw: vec2<f32>,
};

@vertex
fn vs_main(in: VertexIn) -> VertexOut {
    let world_pos = (obj.model * vec4<f32>(in.position, 1.0)).xyz;
    let clip_gl = frame.view_proj * vec4<f32>(world_pos, 1.0);
    // Align GPU pixel center (x+0.5, y+0.5) with CPU rasterizer sample point (x, y),
    // and convert OpenGL clip Z [-w, w] to wgpu clip Z [0, w].
    let x_wgpu = clip_gl.x + clip_gl.w / frame.viewport.x;
    let y_wgpu = clip_gl.y - clip_gl.w / frame.viewport.y;
    let z_wgpu = (clip_gl.z + clip_gl.w) * 0.5;

    let n_raw = (obj.normal_mat * vec4<f32>(in.normal, 0.0)).xyz;
    let n_len_sq = dot(n_raw, n_raw);
    let world_n = select(vec3<f32>(0.0), n_raw * inverseSqrt(n_len_sq), n_len_sq > 0.0);

    var out: VertexOut;
    out.clip_pos = vec4<f32>(x_wgpu, y_wgpu, z_wgpu, clip_gl.w);
    out.world_pos = world_pos;
    out.normal = world_n;
    out.uv = in.uv;
    out.clip_zw = vec2<f32>(clip_gl.z, clip_gl.w);
    return out;
}

@vertex
fn vs_shadow(in: VertexIn) -> @builtin(position) vec4<f32> {
    let world_pos = (obj.model * vec4<f32>(in.position, 1.0)).xyz;
    let r = world_pos - frame.shadow_centre.xyz;
    let inv_rad = frame.shadow_centre.w;
    let map_size = frame.shadow_right.w;
    let x_ndc = dot(r, frame.shadow_right.xyz) * inv_rad + 1.0 / map_size;
    let y_ndc = dot(r, frame.shadow_up.xyz) * inv_rad - 1.0 / map_size;
    let z_min = frame.shadow_bias.z;
    let z_max = frame.shadow_bias.w;
    let z_ndc = (dot(r, frame.shadow_fwd.xyz) - z_min) / max(z_max - z_min, 1.0e-6);
    return vec4<f32>(x_ndc, y_ndc, z_ndc, 1.0);
}

fn ggx_d(n_dot_h: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let nh = clamp(n_dot_h, 0.0, 1.0);
    let d = nh * nh * (a2 - 1.0) + 1.0;
    return a2 / (PI * d * d);
}

fn smith_v(n_dot_l: f32, n_dot_v: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let lv = sqrt(max(n_dot_v * n_dot_v * (1.0 - a2) + a2, 0.0));
    let ll = sqrt(max(n_dot_l * n_dot_l * (1.0 - a2) + a2, 0.0));
    let denom = n_dot_l * lv + n_dot_v * ll;
    return select(0.0, 0.5 / denom, denom > 0.0);
}

fn schlick_fresnel(f0: vec3<f32>, v_dot_h: f32) -> vec3<f32> {
    let x = clamp(1.0 - v_dot_h, 0.0, 1.0);
    let x5 = x * x * x * x * x;
    return f0 + (vec3<f32>(1.0) - f0) * x5;
}

fn eval_brdf(
    n: vec3<f32>,
    v: vec3<f32>,
    l: vec3<f32>,
    base: vec3<f32>,
    metallic: f32,
    roughness: f32,
) -> vec3<f32> {
    let n_dot_l = dot(n, l);
    let n_dot_v = dot(n, v);
    if n_dot_l <= 0.0 || n_dot_v <= 0.0 {
        return vec3<f32>(0.0);
    }
    let h_sum = l + v;
    let h_len_sq = dot(h_sum, h_sum);
    if h_len_sq <= 0.0 {
        return vec3<f32>(0.0);
    }
    let h = h_sum * inverseSqrt(h_len_sq);
    let n_dot_h = max(dot(n, h), 0.0);
    let v_dot_h = abs(dot(v, h));
    let r = clamp(roughness, 0.0, 1.0);
    let alpha = max(r * r, MIN_ALPHA);
    let d = ggx_d(n_dot_h, alpha);
    let vis = smith_v(n_dot_l, n_dot_v, alpha);
    let m = clamp(metallic, 0.0, 1.0);
    let b = max(base, vec3<f32>(0.0));
    let f0 = mix(vec3<f32>(0.04), b, m);
    let f = schlick_fresnel(f0, v_dot_h);
    let c_diff = b * (1.0 - m);
    return (vec3<f32>(1.0) - f) * c_diff * INV_PI + f * (d * vis);
}

fn sample_env_mip(dir: vec3<f32>, mip: i32) -> vec3<f32> {
    let d_len_sq = dot(dir, dir);
    let d = select(vec3<f32>(0.0, 1.0, 0.0), dir * inverseSqrt(d_len_sq), d_len_sq > 0.0);
    let phi = select(0.0, atan2(d.z, d.x), abs(d.x) > 1.0e-7 || abs(d.z) > 1.0e-7);
    let u = clamp(phi * INV_TAU + 0.5, 0.0, 1.0);
    let v = clamp(0.5 - asin(clamp(d.y, -1.0, 1.0)) * INV_PI, 0.0, 1.0);

    let w = i32(frame.hemi_sky.w);
    let h = i32(frame.hemi_ground.w);
    let x = u * f32(w) - 0.5;
    let y = v * f32(h) - 0.5;
    let x0 = i32(floor(x));
    let y0 = i32(floor(y));
    let tx = x - f32(x0);
    let ty = y - f32(y0);

    let row_off = mip * h;
    let ix0 = ((x0 % w) + w) % w;
    let ix1 = (((x0 + 1) % w) + w) % w;
    let iy0 = clamp(y0, 0, h - 1) + row_off;
    let iy1 = clamp(y0 + 1, 0, h - 1) + row_off;

    let c00 = textureLoad(env_tex, vec2<i32>(ix0, iy0), 0).rgb;
    let c10 = textureLoad(env_tex, vec2<i32>(ix1, iy0), 0).rgb;
    let c01 = textureLoad(env_tex, vec2<i32>(ix0, iy1), 0).rgb;
    let c11 = textureLoad(env_tex, vec2<i32>(ix1, iy1), 0).rgb;

    let a = mix(c00, c10, tx);
    let b = mix(c01, c11, tx);
    return mix(a, b, ty);
}

fn sample_env(dir: vec3<f32>, roughness: f32) -> vec3<f32> {
    if frame.light_color.w > 0.5 {
        return frame.env_const.rgb;
    }
    let mip_count = i32(frame.hemi_up.w);
    let r = clamp(roughness, 0.0, 1.0);
    let t = r * f32(max(mip_count - 1, 0));
    let mip0 = i32(floor(t));
    let mip1 = min(mip0 + 1, max(mip_count - 1, 0));
    let f = t - f32(mip0);
    let a = sample_env_mip(dir, mip0);
    let b = sample_env_mip(dir, mip1);
    return mix(a, b, f);
}

fn sample_brdf_lut(n_dot_v: f32, roughness: f32) -> vec2<f32> {
    let size = i32(frame.env_const.w);
    let max_idx = size - 1;
    let x = clamp(roughness, 0.0, 1.0) * f32(max_idx);
    let y = clamp(n_dot_v, 0.0, 1.0) * f32(max_idx);
    let x0 = min(i32(floor(x)), max_idx);
    let y0 = min(i32(floor(y)), max_idx);
    let x1 = min(x0 + 1, max_idx);
    let y1 = min(y0 + 1, max_idx);
    let tx = x - f32(x0);
    let ty = y - f32(y0);

    let c00 = textureLoad(lut_tex, vec2<i32>(x0, y0), 0).rg;
    let c10 = textureLoad(lut_tex, vec2<i32>(x1, y0), 0).rg;
    let c01 = textureLoad(lut_tex, vec2<i32>(x0, y1), 0).rg;
    let c11 = textureLoad(lut_tex, vec2<i32>(x1, y1), 0).rg;

    let a = mix(c00, c10, tx);
    let b = mix(c01, c11, tx);
    return mix(a, b, ty);
}

fn shadow_visibility(world_pos: vec3<f32>, geom_n: vec3<f32>) -> f32 {
    if frame.viewport.z < 0.5 {
        return 1.0;
    }
    let to_light = frame.light_dir.xyz;
    let cos_a = abs(dot(geom_n, to_light));
    let sin_a = sqrt(max(1.0 - cos_a * cos_a, 0.0));
    let max_slope = frame.shadow_bias.y;
    let slope = select(max_slope, min(sin_a / cos_a, max_slope), cos_a > 0.0);
    let bias = frame.shadow_up.w * (frame.shadow_fwd.w + frame.shadow_bias.x * slope);

    let r = world_pos - frame.shadow_centre.xyz;
    let inv_rad = frame.shadow_centre.w;
    let size = i32(frame.shadow_right.w);
    let size_f = frame.shadow_right.w;
    let u = (dot(r, frame.shadow_right.xyz) * inv_rad * 0.5 + 0.5) * size_f;
    let v = (0.5 - dot(r, frame.shadow_up.xyz) * inv_rad * 0.5) * size_f;
    let dist = dot(r, frame.shadow_fwd.xyz);

    let z_min = frame.shadow_bias.z;
    let z_span = max(frame.shadow_bias.w - z_min, 1.0e-6);

    let cu = i32(floor(u + 0.5));
    let cv = i32(floor(v + 0.5));
    let radius = i32(frame.viewport.w);

    if radius <= 0 {
        if cu >= 0 && cv >= 0 && cu < size && cv < size {
            let d_norm = textureLoad(shadow_tex, vec2<i32>(cu, cv), 0);
            if d_norm < 1.0 {
                let d_map = z_min + d_norm * z_span;
                if dist - bias > d_map {
                    return 0.0;
                }
            }
        }
        return 1.0;
    }

    var lit = 0.0;
    var count = 0.0;
    for (var dy = -radius; dy <= radius; dy = dy + 1) {
        for (var dx = -radius; dx <= radius; dx = dx + 1) {
            let iu = cu + dx;
            let iv = cv + dy;
            if iu < 0 || iv < 0 || iu >= size || iv >= size {
                continue;
            }
            count = count + 1.0;
            let d_norm = textureLoad(shadow_tex, vec2<i32>(iu, iv), 0);
            if d_norm >= 1.0 {
                lit = lit + 1.0;
            } else {
                let d_map = z_min + d_norm * z_span;
                if !(dist - bias > d_map) {
                    lit = lit + 1.0;
                }
            }
        }
    }
    return select(1.0, lit / count, count > 0.0);
}

fn shade_linear(in: VertexOut) -> vec3<f32> {
    // Call derivatives and textureSample in uniform control flow before any discard/branch.
    let dpdx_w = dpdx(in.world_pos);
    let dpdy_w = dpdy(in.world_pos);
    let tex_base = textureSample(base_color_tex, base_color_samp, in.uv);
    let tex_mr = textureSample(mr_tex, mr_samp, in.uv);

    let alpha = clamp(obj.base_color.a * tex_base.a, 0.0, 1.0);
    let cutoff = obj.pbr_factors.z;
    if cutoff >= 0.0 && alpha < cutoff {
        discard;
    }

    let base = obj.base_color.rgb * tex_base.rgb;
    let metallic = obj.pbr_factors.x * tex_mr.b;
    let roughness = obj.pbr_factors.y * tex_mr.g;

    let to_eye = frame.eye_pos.xyz - in.world_pos;
    let n_len_sq = dot(in.normal, in.normal);
    let v_len_sq = dot(to_eye, to_eye);
    if n_len_sq <= 0.0 || v_len_sq <= 0.0 {
        return obj.emissive.rgb;
    }

    var n = in.normal * inverseSqrt(n_len_sq);
    let v = to_eye * inverseSqrt(v_len_sq);
    if dot(n, v) < 0.0 {
        n = -n;
    }

    let g_raw = cross(dpdx_w, dpdy_w);
    let g_len_sq = dot(g_raw, g_raw);
    let geom_n = select(n, g_raw * inverseSqrt(g_len_sq), g_len_sq > 1.0e-20);
    let vis = clamp(shadow_visibility(in.world_pos, geom_n), 0.0, 1.0);

    let n_dot_v = clamp(dot(n, v), 0.0, 1.0);
    let b_pos = max(base, vec3<f32>(0.0));
    let m_clamp = clamp(metallic, 0.0, 1.0);
    let f0 = mix(vec3<f32>(0.04), b_pos, m_clamp);
    let c_diff = b_pos * (1.0 - m_clamp);

    var color = obj.emissive.rgb;
    let l = frame.light_dir.xyz;
    let n_dot_l = dot(n, l);
    if n_dot_l > 0.0 && dot(l, l) > 0.0 {
        let f = eval_brdf(n, v, l, base, metallic, roughness);
        color = color + f * frame.light_color.rgb * (n_dot_l * vis);
    }

    let intensity = frame.light_dir.w;
    let fresnel = schlick_fresnel(f0, n_dot_v);
    let w_hemi = clamp(dot(n, frame.hemi_up.xyz) * 0.5 + 0.5, 0.0, 1.0);
    let hemi = mix(frame.hemi_ground.rgb, frame.hemi_sky.rgb, w_hemi);
    color = color + c_diff * (vec3<f32>(1.0) - fresnel) * hemi * intensity;

    let r = reflect(-v, n);
    let env_c = sample_env(r, roughness);
    let lut = sample_brdf_lut(n_dot_v, roughness);
    let spec_ibl = env_c * (f0 * lut.x + vec3<f32>(lut.y));
    color = color + spec_ibl * intensity;

    return color;
}

fn tonemap_khronos(raw_color: vec3<f32>) -> vec3<f32> {
    var color = max(raw_color, vec3<f32>(0.0));
    let start_c: f32 = 0.8 - 0.04;
    let desat: f32 = 0.15;
    let x = min(color.r, min(color.g, color.b));
    let offset = select(0.04, x - 6.25 * x * x, x < 0.08);
    color = color - vec3<f32>(offset);
    let peak = max(color.r, max(color.g, color.b));
    if peak < start_c {
        return color;
    }
    let d = 1.0 - start_c;
    let new_peak = 1.0 - d * d / (peak + d - start_c);
    let scale = new_peak / peak;
    color = color * scale;
    let g = 1.0 - 1.0 / (desat * (peak - new_peak) + 1.0);
    return mix(color, vec3<f32>(new_peak), g);
}

fn linear_to_srgb_vec3(c: vec3<f32>) -> vec3<f32> {
    let clamped = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    let lo = clamped * 12.92;
    let hi = 1.055 * pow(max(clamped, vec3<f32>(0.0031308)), vec3<f32>(1.0 / 2.4)) - 0.055;
    return clamp(select(hi, lo, clamped <= vec3<f32>(0.0031308)), vec3<f32>(0.0), vec3<f32>(1.0));
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let linear = shade_linear(in);
    let exposed = linear * frame.eye_pos.w;
    let mapped = tonemap_khronos(exposed);
    let srgb = linear_to_srgb_vec3(mapped);
    return vec4<f32>(srgb, 1.0);
}

@fragment
fn fs_hdr(in: VertexOut) -> @location(0) vec4<f32> {
    let linear = shade_linear(in);
    let z_ndc_gl = in.clip_zw.x / in.clip_zw.y;
    return vec4<f32>(linear, z_ndc_gl);
}

struct BlendOut {
    // rgb = linear radiance, a = alpha. Blended with ALPHA_BLENDING; the alpha channel of this target
    // holds the opaque pass's depth marker and is masked off.
    @location(0) color: vec4<f32>,
    // rgb = 1 blended with ALPHA_BLENDING, so the red channel accumulates a + dst * (1 - a): the
    // blended coverage of the pixel.
    @location(1) coverage: vec4<f32>,
}

@fragment
fn fs_hdr_blend(in: VertexOut) -> BlendOut {
    // Sample before shade_linear so the texture read stays in uniform control flow.
    let tex_base = textureSample(base_color_tex, base_color_samp, in.uv);
    let alpha = clamp(obj.base_color.a * tex_base.a, 0.0, 1.0);
    let linear = shade_linear(in);
    var out: BlendOut;
    out.color = vec4<f32>(linear, alpha);
    out.coverage = vec4<f32>(1.0, 1.0, 1.0, alpha);
    return out;
}
