@group(0) @binding(4) var samples: texture_multisampled_2d<f32>;

// Takes a pixel together with a layer that nothing lies in front of. That spares drawing the layer
// over every sample first.
@fragment
fn fs_veiled(in: Quad) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(in.clip.xy);
    let edge = at_edge(pixel);
    var over = vec4<f32>(0.0);
    if (!edge) {
        over = inside(pixel);
    }
    var texels: array<vec4<f32>, 4>;
    for (var i = 0; i < 4; i = i + 1) {
        if (edge) {
            over = nearby(pixel, sample_at(pixel, i));
        }
        texels[i] = textureLoad(samples, pixel, i) * (1.0 - over.a) + over;
    }
    return averaged(texels, in.clip);
}
