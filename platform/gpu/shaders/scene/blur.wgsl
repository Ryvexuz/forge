@group(0) @binding(0) var rough: texture_2d<f32>;

// Averages the sixteen rotations of the occlusion pass without crossing depth edges. What small things leave
// of the sun is sharper and gets only its closest neighbours.
@fragment
fn fs_blur(in: Quad) -> @location(0) vec4<f32> {
    let limit = vec2<i32>(textureDimensions(rough)) - 1;
    let pixel = vec2<i32>(in.clip.xy);
    let here = textureLoad(rough, pixel, 0).g;
    var sum = vec3<f32>(0.0);
    var total = vec3<f32>(0.0);
    for (var y = -2; y < 2; y = y + 1) {
        for (var x = -2; x < 2; x = x + 1) {
            let texel = textureLoad(rough, clamp(pixel + vec2<i32>(x, y), vec2<i32>(0), limit), 0);
            let weight = max(1.0 - abs(texel.g - here) / (0.03 * here + 0.03), 0.0) + 1e-4;
            let weights = vec3<f32>(weight, select(0.0, weight, max(abs(x), abs(y)) < 2), weight);
            sum = sum + texel.rba * weights;
            total = total + weights;
        }
    }
    sum = sum / total;
    return vec4<f32>(min(sum.x, 1.0), here, sum.y, sum.z);
}
