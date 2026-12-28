@group(0) @binding(2) var<uniform> g: Globals;
@group(0) @binding(3) var<storage, read> eyes: vec4<f32>;   // from eyes_adapt.wgsl

// How much light the glare of a place has at most, where one is what the screen can show. A lamp at night is
// hundreds of times as bright, and would cover all around it.
const MOST: f32 = 12.0;

// The first picture of the glare. It is a share of all light, so nothing is taken away from the dim parts here. What is
// far too bright counts as less and keeps its colour, by what the picture shows and not by its light: twice the
// light at half the exposure has the same glare.
@fragment
fn fs_glare(in: Quad) -> @location(0) vec4<f32> {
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
    let shown = exposure() * max(c.r, max(c.g, c.b));
    return vec4<f32>(c * min(MOST / max(shown, 1e-3), 1.0), 1.0);
}
