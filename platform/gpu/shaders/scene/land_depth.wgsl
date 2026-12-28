// Depth of height fields, for the camera and for shadow maps. depth_grid.wgsl or depth_wide.wgsl comes
// before this.
struct Caster {
    light: mat4x4<f32>,
    air: vec4<f32>,
    eye: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(0) var<uniform> caster: Caster;

@vertex
fn vs_depth(@builtin(vertex_index) index: u32, @location(0) node: vec3<u32>)
    -> @invariant @builtin(position) vec4<f32> {
    return g.view_proj * vec4<f32>(corner_of(node, index), 1.0);
}

@vertex
fn vs_shadow(@builtin(vertex_index) index: u32, @location(0) node: vec3<u32>)
    -> @builtin(position) vec4<f32> {
    return on_map(caster.light, corner_of(node, index));
}
