@group(0) @binding(0) var samples: Colors;
@group(0) @binding(1) var<uniform> g: Globals;
@group(0) @binding(2) var<storage, read> eyes: vec4<f32>;   // from eyes_adapt.wgsl

@fragment
fn fs_resolve(in: Quad) -> @location(0) vec4<f32> {
    let at = vec2<i32>(in.clip.xy);
    var texels: array<vec4<f32>, SAMPLES>;
    for (var i = 0; i < SAMPLES; i = i + 1) {
        texels[i] = textureLoad(samples, at, i);
    }
    return averaged(texels, in.clip);
}
