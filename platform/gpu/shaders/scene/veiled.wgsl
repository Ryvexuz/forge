@group(0) @binding(4) var samples: Colors;
@group(0) @binding(5) var<storage, read> eyes: vec4<f32>;   // from eyes_adapt.wgsl

// Takes a pixel together with a layer that nothing lies in front of. That spares drawing the layer
// over every sample first.
@fragment
fn fs_veiled(in: Quad) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(in.clip.xy);
    var texels: array<vec4<f32>, SAMPLES>;
    for (var i = 0; i < SAMPLES; i = i + 1) {
        texels[i] = textureLoad(samples, pixel, i);
    }
    if (features == 1u) {
        let some = around(pixel);
        if (!is_empty(some)) {
            let far = walls(pixel);
            for (var i = 0; i < SAMPLES; i = i + 1) {
                let over = before(some, far, sample_at(pixel, i));
                texels[i] = texels[i] * (1.0 - over.a) + over;
            }
        }
        return averaged(texels, in.clip);
    }
    let edge = at_edge(pixel);
    var over = textureLoad(veil, pixel, 0);
    for (var i = 0; i < SAMPLES; i = i + 1) {
        if (edge) {
            over = nearby(pixel, sample_at(pixel, i));
        }
        texels[i] = texels[i] * (1.0 - over.a) + over;
    }
    return averaged(texels, in.clip);
}
