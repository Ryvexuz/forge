// The points of land_depth.wgsl where only those near the eye are there, and pieces with holes.
@group(1) @binding(0) var<uniform> land: Wide;
@group(1) @binding(1) var heights: texture_2d_array<u32>;

fn corner_of(node: vec3<u32>, index: u32) -> vec3<f32> {
    return wide_corner(node, index);
}

struct HoledOut {
    // The same values as without holes.
    @invariant @builtin(position) clip: vec4<f32>,
    @location(0) place: vec2<f32>,
};

@vertex
fn vs_holed_depth(@builtin(vertex_index) index: u32, @location(0) node: vec3<u32>) -> HoledOut {
    let world = corner_of(node, index);
    return HoledOut(g.view_proj * vec4<f32>(world, 1.0), world.xz);
}

@vertex
fn vs_holed_shadow(@builtin(vertex_index) index: u32, @location(0) node: vec3<u32>) -> HoledOut {
    let world = corner_of(node, index);
    let at = caster.light * vec4<f32>(world, 1.0);
    return HoledOut(vec4<f32>(at.x * 2.0 - at.w, at.w - at.y * 2.0, max(at.z, caster.cut.x), at.w), world.xz);
}

@fragment
fn fs_cut_ground(in: HoledOut) {
    if (missing_at(in.place)) {
        discard;
    }
}
