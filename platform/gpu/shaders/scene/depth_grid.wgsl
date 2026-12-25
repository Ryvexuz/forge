// The points of land_depth.wgsl in one texture.
@group(1) @binding(0) var<uniform> land: Land;
@group(1) @binding(1) var heights: texture_2d<f32>;

fn corner_of(node: vec3<u32>, index: u32) -> vec3<f32> {
    return land_corner(land, heights, node, index);
}
