@group(0) @binding(0) var samples: texture_multisampled_2d<f32>;
@group(0) @binding(1) var<uniform> g: Globals;

@fragment
fn fs_resolve(in: Quad) -> @location(0) vec4<f32> {
    let at = vec2<i32>(in.clip.xy);
    return averaged(array<vec4<f32>, 4>(
        textureLoad(samples, at, 0),
        textureLoad(samples, at, 1),
        textureLoad(samples, at, 2),
        textureLoad(samples, at, 3),
    ), in.clip);
}
