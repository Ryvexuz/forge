@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var linear_clamp: sampler;

fn tap(uv: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(source, linear_clamp, uv, 0.0).rgb;
}

fn shrink(uv: vec2<f32>) -> vec3<f32> {
    let t = 1.0 / vec2<f32>(textureDimensions(source));
    let inner = tap(uv + t * vec2<f32>(-1.0, -1.0)) + tap(uv + t * vec2<f32>(1.0, -1.0))
        + tap(uv + t * vec2<f32>(-1.0, 1.0)) + tap(uv + t * vec2<f32>(1.0, 1.0));
    let cross = tap(uv + t * vec2<f32>(-2.0, 0.0)) + tap(uv + t * vec2<f32>(2.0, 0.0))
        + tap(uv + t * vec2<f32>(0.0, -2.0)) + tap(uv + t * vec2<f32>(0.0, 2.0));
    let corner = tap(uv + t * vec2<f32>(-2.0, -2.0)) + tap(uv + t * vec2<f32>(2.0, -2.0))
        + tap(uv + t * vec2<f32>(-2.0, 2.0)) + tap(uv + t * vec2<f32>(2.0, 2.0));
    return inner * 0.125 + tap(uv) * 0.125 + cross * 0.0625 + corner * 0.03125;
}

@fragment
fn fs_halve(in: Quad) -> @location(0) vec4<f32> {
    return textureSampleLevel(source, linear_clamp, in.uv, 0.0);
}

// Glare is a share of all light, so nothing is taken away from the dim parts here. What is far brighter than all
// else counts as less, and keeps its colour.
@fragment
fn fs_bright(in: Quad) -> @location(0) vec4<f32> {
    // Where pictures add up the source is up to four times as wide, and four taps have most of it.
    let wide = fwidth(in.uv);
    let far = wide * vec2<f32>(textureDimensions(source)) > vec2<f32>(2.5);
    var c = vec3<f32>(0.0);
    if (all(far)) {
        let t = 0.25 * wide;
        c = 0.25 * (tap(in.uv - t) + tap(in.uv + t) + tap(in.uv + vec2<f32>(t.x, -t.y)) + tap(in.uv + vec2<f32>(-t.x, t.y)));
    } else {
        c = shrink(in.uv);
    }
    return vec4<f32>(c * min(12.0 / max(max(c.r, max(c.g, c.b)), 1e-3), 1.0), 1.0);
}

@fragment
fn fs_shrink(in: Quad) -> @location(0) vec4<f32> {
    return vec4<f32>(shrink(in.uv), 1.0);
}

// What the wider levels have of all light. Each is twice as wide as the one before and has a little less, so there
// is no width at which the glare ends.
const WIDER: f32 = 0.7;

@fragment
fn fs_grow(in: Quad) -> @location(0) vec4<f32> {
    let t = 1.0 / vec2<f32>(textureDimensions(source));
    var sum = tap(in.uv) * 4.0;
    sum = sum + 2.0 * (tap(in.uv + vec2<f32>(t.x, 0.0)) + tap(in.uv - vec2<f32>(t.x, 0.0))
        + tap(in.uv + vec2<f32>(0.0, t.y)) + tap(in.uv - vec2<f32>(0.0, t.y)));
    sum = sum + tap(in.uv + t) + tap(in.uv - t)
        + tap(in.uv + vec2<f32>(t.x, -t.y)) + tap(in.uv + vec2<f32>(-t.x, t.y));
    return vec4<f32>(sum / 16.0, WIDER);
}
