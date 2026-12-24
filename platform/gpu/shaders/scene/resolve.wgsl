@group(0) @binding(0) var samples: texture_multisampled_2d<f32>;
@group(0) @binding(1) var<uniform> g: Globals;

// Weighs samples by brightness first, so an edge against something bright stays smooth after the
// tone curve instead of taking the bright side.
@fragment
fn fs_resolve(in: Quad) -> @location(0) vec4<f32> {
    let at = vec2<i32>(in.clip.xy);
    var sum = vec4<f32>(0.0);
    for (var i = 0; i < 4; i = i + 1) {
        let c = clamp(textureLoad(samples, at, i).rgb, vec3<f32>(0.0), vec3<f32>(200.0));
        let w = 1.0 / (1.0 + max(c.r, max(c.g, c.b)));
        sum = sum + vec4<f32>(c * w, w);
    }
    // Noise of its own: the samples have already been rounded with the noise of this pixel.
    return vec4<f32>(stored(sum.rgb / sum.a, in.clip.xy + vec2<f32>(37.0, 17.0)), 1.0);
}
