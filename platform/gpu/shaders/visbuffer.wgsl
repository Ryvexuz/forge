// `gpu::visbuffer`'s part of the visibility buffer shader: its uniforms, the albedo texture and
// the two functions that `visbuffer_shared.wgsl` calls. That file is appended to this one.

struct Uniforms {
    view_proj: mat4x4<f32>,
    cam_eye: vec4<f32>,        // xyz = eye, w = near
    cam_right: vec4<f32>,      // xyz = right, w = far
    cam_up: vec4<f32>,         // xyz = up, w = tan_half_v
    cam_forward: vec4<f32>,    // xyz = forward, w = tan_half_h
    gi_origin_cell: vec4<f32>, // xyz = origin, w = inv_cell_size
    gi_dims: vec4<u32>,        // nx, ny, nz, has_gi
    screen_params: vec4<u32>,  // width, height, debug_mode, enable_backface
    counts: vec4<u32>,         // active_tri_count, active_voxel_count, max_large_tris, max_large_voxels
    sun_dir: vec4<f32>,        // xyz = normalized sun direction, w = mode_flag (0.0 = single-pass, 1.0 = two-pass)
    albedo_params: vec4<f32>,  // x = blend [0..1], y = tex_w, z = tex_h, w = uv_scale
};

// Group 3: Live RGBA8 albedo texture; bindings 0 and 1 are in the shared file.
@group(3) @binding(2) var albedo_tex: texture_2d<f32>;

fn sample_albedo_tex(uv: vec2<f32>) -> vec3<f32> {
    let tw = max(uniforms.albedo_params.y, 1.0);
    let th = max(uniforms.albedo_params.z, 1.0);
    let fx = clamp(uv.x, 0.0, 1.0) * (tw - 1.0);
    let fy = clamp(uv.y, 0.0, 1.0) * (th - 1.0);
    let x0 = i32(floor(fx));
    let y0 = i32(floor(fy));
    let x1 = min(x0 + 1, i32(tw) - 1);
    let y1 = min(y0 + 1, i32(th) - 1);
    let tx = fx - f32(x0);
    let ty = fy - f32(y0);
    let c00 = textureLoad(albedo_tex, vec2<i32>(x0, y0), 0).xyz;
    let c10 = textureLoad(albedo_tex, vec2<i32>(x1, y0), 0).xyz;
    let c01 = textureLoad(albedo_tex, vec2<i32>(x0, y1), 0).xyz;
    let c11 = textureLoad(albedo_tex, vec2<i32>(x1, y1), 0).xyz;
    return mix(mix(c00, c10, tx), mix(c01, c11, tx), ty);
}

fn tri_world_normal(
    model: mat4x4<f32>,
    n0: vec3<f32>,
    n1: vec3<f32>,
    n2: vec3<f32>,
    b0: f32,
    b1: f32,
    b2: f32,
) -> vec3<f32> {
    return blend_normals_then_transform(model, n0, n1, n2, b0, b1, b2);
}

fn tri_albedo(vertex_albedo: vec3<f32>, world_pos: vec3<f32>, normal: vec3<f32>) -> vec3<f32> {
    var albedo = vertex_albedo;
    if (uniforms.albedo_params.x > 0.001) {
        let uv_base = select(
            vec2<f32>(world_pos.x, -world_pos.y),
            world_pos.xz,
            abs(normal.y) > 0.65,
        );
        let tex_uv = fract(uv_base * uniforms.albedo_params.w + vec2<f32>(0.5, 0.5));
        let tex_col = sample_albedo_tex(tex_uv);
        albedo = mix(albedo, tex_col, clamp(uniforms.albedo_params.x, 0.0, 1.0));
    }
    return albedo;
}
