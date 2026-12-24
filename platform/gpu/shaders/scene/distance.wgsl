@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var depth: texture_depth_multisampled_2d;

// Distance along the view for one pixel in four. A small texture of its own spares the occlusion
// taps from jumping around in the large multisampled one.
@fragment
fn fs_distance(in: Quad) -> @location(0) vec4<f32> {
    let limit = vec2<i32>(textureDimensions(depth)) - 1;
    let at = min(vec2<i32>(in.clip.xy) * 2 + 1, limit);
    return vec4<f32>(g.up.w / max(textureLoad(depth, at, 0), 1e-7), 0.0, 0.0, 1.0);
}
