// `adaptive-render`'s part of the visibility buffer shader: its uniforms and the two functions
// that `gpu`'s `visbuffer_shared.wgsl` calls. That file is appended to this one.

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
};

fn normalize_or_up(v: vec3<f32>) -> vec3<f32> {
    let l2 = dot(v, v);
    if (l2 > 1e-24) {
        return v * inverseSqrt(l2);
    }
    return vec3<f32>(0.0, 1.0, 0.0);
}

// Whether `model` only rotates, mirrors, moves and scales uniformly, up to rounding.
fn scales_uniformly(model: mat4x4<f32>) -> bool {
    let x = model[0].xyz;
    let y = model[1].xyz;
    let z = model[2].xyz;
    let len2 = vec3<f32>(dot(x, x), dot(y, y), dot(z, z));
    let skew = abs(vec3<f32>(dot(x, y), dot(y, z), dot(z, x)));
    let tolerance = 1e-4 * max(len2.x, max(len2.y, len2.z));
    return all(abs(len2 - len2.yzx) <= vec3<f32>(tolerance)) && all(skew <= vec3<f32>(tolerance));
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
    // With uniform scale the order of blending and transforming only changes the rounding, so
    // use the shared order.
    if (scales_uniformly(model)) {
        return blend_normals_then_transform(model, n0, n1, n2, b0, b1, b2);
    }
    // A stretched instance (which `DagInstance` does not support) has its vertex normals
    // transformed and normalized before blending.
    let wn0 = normalize_or_up((model * vec4<f32>(n0, 0.0)).xyz);
    let wn1 = normalize_or_up((model * vec4<f32>(n1, 0.0)).xyz);
    let wn2 = normalize_or_up((model * vec4<f32>(n2, 0.0)).xyz);
    return normalize_or_up(b0 * wn0 + b1 * wn1 + b2 * wn2);
}

fn tri_albedo(vertex_albedo: vec3<f32>, world_pos: vec3<f32>, normal: vec3<f32>) -> vec3<f32> {
    return vertex_albedo;
}
