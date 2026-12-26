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

// Only what is brighter than sunlit ground feeds the bloom.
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
    let level = max(c.r, max(c.g, c.b));
    let kept = max(level - 1.15, 0.0);
    return vec4<f32>(min(c * (kept / max(level, 0.001)), vec3<f32>(12.0)), 1.0);
}

@fragment
fn fs_shrink(in: Quad) -> @location(0) vec4<f32> {
    return vec4<f32>(shrink(in.uv), 1.0);
}

@fragment
fn fs_grow(in: Quad) -> @location(0) vec4<f32> {
    let t = 1.0 / vec2<f32>(textureDimensions(source));
    var sum = tap(in.uv) * 4.0;
    sum = sum + 2.0 * (tap(in.uv + vec2<f32>(t.x, 0.0)) + tap(in.uv - vec2<f32>(t.x, 0.0))
        + tap(in.uv + vec2<f32>(0.0, t.y)) + tap(in.uv - vec2<f32>(0.0, t.y)));
    sum = sum + tap(in.uv + t) + tap(in.uv - t)
        + tap(in.uv + vec2<f32>(t.x, -t.y)) + tap(in.uv + vec2<f32>(-t.x, t.y));
    return vec4<f32>(sum / 16.0, 1.0);
}
