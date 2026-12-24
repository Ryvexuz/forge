@group(0) @binding(0) var rough: texture_2d<f32>;

// Averages the sixteen rotations of the occlusion pass without crossing depth edges.
@fragment
fn fs_blur(in: Quad) -> @location(0) vec4<f32> {
    let limit = vec2<i32>(textureDimensions(rough)) - 1;
    let pixel = vec2<i32>(in.clip.xy);
    let here = textureLoad(rough, pixel, 0).g;
    var sum = 0.0;
    var total = 0.0;
    for (var y = -2; y < 2; y = y + 1) {
        for (var x = -2; x < 2; x = x + 1) {
            let texel = textureLoad(rough, clamp(pixel + vec2<i32>(x, y), vec2<i32>(0), limit), 0).rg;
            let weight = max(1.0 - abs(texel.g - here) / (0.03 * here + 0.03), 0.0) + 1e-4;
            sum = sum + texel.r * weight;
            total = total + weight;
        }
    }
    return vec4<f32>(sum / total, here, 0.0, 1.0);
}
