// `adaptive-render`'s part of the visibility buffer shader: its uniforms and the function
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

fn tri_albedo(vertex_albedo: vec3<f32>, world_pos: vec3<f32>, normal: vec3<f32>) -> vec3<f32> {
    return vertex_albedo;
}
