// Depth of height fields, for the camera and for shadow maps.
struct Caster {
    light: mat4x4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(0) var<uniform> caster: Caster;
@group(1) @binding(0) var<uniform> land: Land;
@group(1) @binding(1) var heights: texture_2d<f32>;

@vertex
fn vs_depth(@builtin(vertex_index) index: u32, @location(0) node: vec3<u32>)
    -> @invariant @builtin(position) vec4<f32> {
    return g.view_proj * vec4<f32>(land_corner(land, heights, node, index), 1.0);
}

@vertex
fn vs_shadow(@builtin(vertex_index) index: u32, @location(0) node: vec3<u32>)
    -> @builtin(position) vec4<f32> {
    let at = caster.light * vec4<f32>(land_corner(land, heights, node, index), 1.0);
    // As in shadow.wgsl.
    return vec4<f32>(at.x * 2.0 - at.w, at.w - at.y * 2.0, max(at.z, 0.0), at.w);
}
