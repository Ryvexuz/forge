@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var depth: texture_depth_multisampled_2d;

// 1 when the layer has half the size of the picture.
override features: u32 = 0u;

// Depth of the scene for a layer of particles, with one sample.
@fragment
fn fs_cut_to_layer(in: Quad) -> @builtin(frag_depth) f32 {
    let limit = vec2<i32>(textureDimensions(depth)) - 1;
    let pixel = vec2<i32>(in.clip.xy);
    let at = select(pixel, pixel * 2 + 1, features == 1u);
    return textureLoad(depth, min(at, limit), 0);
}
